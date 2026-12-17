use super::*;
use axum::{Router, extract::Request, http::StatusCode, middleware, response::IntoResponse};
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use std::sync::atomic::AtomicUsize;
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle, time::Instant};

const TEST_TOKEN: &str = "synthetic-private-discovery-0123456789";
const LIMIT: Duration = Duration::from_secs(8);

#[derive(Clone, Default)]
struct ToolOwner {
    calls: Arc<AtomicUsize>,
    tools: Vec<Tool>,
    instructions: Option<String>,
}

impl ServerHandler for ToolOwner {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.instructions = self.instructions.clone();
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, rmcp::ErrorData> {
        Ok(ListToolsResult {
            tools: self.tools.clone(),
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, rmcp::ErrorData> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if request.name == "reject" {
            return Err(rejection());
        }
        Ok(CallToolResult::success(vec![ContentBlock::text("owner reply")]).into())
    }
}

fn rejection() -> rmcp::ErrorData {
    rmcp::ErrorData::invalid_params("owner rejected parameters", Some(json!({"field":"target"})))
}

struct HttpFixture {
    url: String,
    task: JoinHandle<std::io::Result<()>>,
}

impl HttpFixture {
    async fn serve(router: Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, router).await });
        Self { url, task }
    }
}

impl Drop for HttpFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn state() -> (tempfile::TempDir, Arc<State>) {
    let temp = tempfile::tempdir().unwrap();
    let state = State::at(temp.path().join("state"), vec![temp.path().to_owned()]).unwrap();
    (temp, Arc::new(state))
}

fn record(url: &str) -> Value {
    json!({"url":url,"pid":std::process::id(), "started":"synthetic-first-owner", "token":TEST_TOKEN})
}

async fn bridge_for(state: Arc<State>, owner: &HttpFixture, record: Value) -> Bridge {
    state.write_json(DISCOVERY, &record).unwrap();
    let remote = client_config()
        .serve(StreamableHttpClientTransport::with_client(
            http::local_http_client(None).unwrap(),
            client_configuration(&owner.url, TEST_TOKEN),
        ))
        .await
        .unwrap();
    assert!(!remote.is_closed());
    Bridge::new(
        state,
        BridgeSession {
            remote,
            identity: DiscoveryIdentity(record),
            tools: Vec::new(),
            instructions: None,
            stale: AtomicBool::new(false),
        },
    )
}

fn call(name: &'static str) -> CallToolRequestParams {
    CallToolRequestParams::new(name)
}

#[tokio::test]
async fn expired_idle_session_returns_404_and_bridge_reinitializes_once() {
    let (_temp, state) = state();
    let owner = ToolOwner::default();
    let calls = Arc::clone(&owner.calls);
    let manager = Arc::new(http::session_manager(Duration::from_secs(3600)));
    let service = StreamableHttpService::new(
        move || Ok(owner.clone()),
        Arc::clone(&manager),
        StreamableHttpServerConfig::default(),
    );
    let expires = Arc::new(AtomicUsize::new(0));
    let inits = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&expires);
    let init_count = Arc::clone(&inits);
    let router = Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn(
            move |request: Request, next: middleware::Next| {
                let count = Arc::clone(&count);
                let init_count = Arc::clone(&init_count);
                async move {
                    let is_post = request.method() == axum::http::Method::POST;
                    let is_mcp_request = is_post || request.method() == axum::http::Method::GET;
                    if is_post && !request.headers().contains_key("mcp-session-id") {
                        init_count.fetch_add(1, Ordering::Relaxed);
                    }
                    let response = next.run(request).await;
                    if is_mcp_request && response.status() == StatusCode::NOT_FOUND {
                        count.fetch_add(1, Ordering::Relaxed);
                    }
                    response
                }
            },
        ));
    let owner = HttpFixture::serve(router).await;
    let bridge = bridge_for(state, &owner, record(&owner.url)).await;
    use rmcp::transport::streamable_http_server::session::SessionManager;
    let original = {
        let sessions = manager.sessions.read().await;
        assert_eq!(sessions.len(), 1);
        sessions.keys().next().unwrap().clone()
    };
    // Expire only the original session. Its replacement must survive a slow CI handshake.
    tokio::time::timeout(LIMIT, manager.close_session(&original))
        .await
        .expect("original MCP session did not close")
        .unwrap();
    assert!(!manager.sessions.read().await.contains_key(&original));

    let result = bridge
        .forward(call("test"), Some(Instant::now() + LIMIT))
        .await;
    assert!(result.is_ok(), "{result:?}");
    // In rmcp 3.14+, closing the session drops the standalone GET stream before
    // close_session returns, so the 404 that triggers reinitialization can occur
    // on either the reconnecting GET listener or the next POST.
    assert!(expires.load(Ordering::Relaxed) >= 1);
    assert_eq!(inits.load(Ordering::Relaxed), 2);
    let replacements = manager.sessions.read().await;
    assert_eq!(replacements.len(), 1);
    assert!(!replacements.contains_key(&original));
    drop(replacements);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    drop(bridge);
    drop(owner);
}

#[tokio::test]
async fn bridge_returns_the_original_mcp_code_message_and_data() {
    let (_temp, state) = state();
    let tool = ToolOwner::default();
    let calls = Arc::clone(&tool.calls);
    let service = StreamableHttpService::new(
        move || Ok(tool.clone()),
        Arc::new(http::session_manager(LIMIT)),
        StreamableHttpServerConfig::default(),
    );
    let owner = HttpFixture::serve(Router::new().nest_service("/mcp", service)).await;
    let bridge = bridge_for(state, &owner, record(&owner.url)).await;
    let expired = bridge
        .forward(call("reject"), Some(Instant::now()))
        .await
        .unwrap_err();
    assert_eq!(expired.message, REQUEST_TIMED_OUT);
    let expected = rejection();
    let error = bridge
        .forward(call("reject"), Some(Instant::now() + LIMIT))
        .await
        .unwrap_err();
    assert_eq!(error.code, expected.code);
    assert_eq!(error.message, expected.message);
    assert_eq!(error.data, expected.data);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(bridge.current().unwrap().is_some());
    drop(bridge);
    drop(owner);
}

#[derive(Default)]
struct Control {
    arrived: Notify,
    release: Notify,
    posts: AtomicUsize,
    lose_reply: bool,
}

async fn fixture_owner(
    state: &State,
    token: &str,
    control: Option<Arc<Control>>,
) -> (HttpFixture, Value, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    fixture_owner_with_handler(state, token, control, ToolOwner::default()).await
}

async fn fixture_owner_with_handler(
    state: &State,
    token: &str,
    control: Option<Arc<Control>>,
    tool: ToolOwner,
) -> (HttpFixture, Value, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let calls = Arc::clone(&tool.calls);
    let inits = Arc::new(AtomicUsize::new(0));
    let init_count = Arc::clone(&inits);
    let service = StreamableHttpService::new(
        move || Ok(tool.clone()),
        Arc::new(http::session_manager(LIMIT)),
        StreamableHttpServerConfig::default(),
    );
    let router = Router::new().nest_service("/mcp", service).route(
        "/health",
        axum::routing::get(|| async {
            axum::Json(json!({"ready":true,"backend":"grammers","pid":std::process::id()}))
        }),
    );
    let router = http::authenticated_router(router, token.to_owned(), None).layer(
        middleware::from_fn(move |request: Request, next: middleware::Next| {
            let control = control.clone();
            let init_count = Arc::clone(&init_count);
            async move {
                if request.method() != axum::http::Method::POST {
                    return next.run(request).await;
                }
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, 65536).await.unwrap();
                let json: Value = serde_json::from_slice(&bytes).unwrap();
                let request = Request::from_parts(parts, axum::body::Body::from(bytes));
                if json["method"] == "initialize" {
                    init_count.fetch_add(1, Ordering::Relaxed);
                }
                if json["method"] == "tools/call"
                    && let Some(control) = control
                {
                    control.posts.fetch_add(1, Ordering::Relaxed);
                    if control.lose_reply {
                        let response = next.run(request).await;
                        assert_eq!(response.status(), StatusCode::OK);
                        // The handler ran; only its acknowledgement is lost.
                        return axum::response::Response::builder()
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from("{"))
                            .unwrap();
                    }
                    control.arrived.notify_one();
                    control.release.notified().await;
                    return (
                        StatusCode::UNAUTHORIZED,
                        [(
                            axum::http::header::WWW_AUTHENTICATE,
                            http::OWNER_BEARER_CHALLENGE,
                        )],
                    )
                        .into_response();
                }
                next.run(request).await
            }
        }),
    );
    let owner = HttpFixture::serve(router).await;
    let value = json!({"url":owner.url,"pid":std::process::id(),"started":"synthetic-generation","token":token,"health_protocol":2});
    state.write_json(DISCOVERY, &value).unwrap();
    (owner, value, calls, inits)
}

fn owner_lease(state: &State) -> std::fs::File {
    let path = state.root().join("http-service.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    fs2::FileExt::try_lock_exclusive(&file).unwrap();
    file
}

fn owner_with_catalogue(names: &[&str], instructions: &str) -> ToolOwner {
    let tools = names
        .iter()
        .map(|name| {
            serde_json::from_value(json!({
                "name": name,
                "description": format!("Synthetic {name} capability"),
                "inputSchema": {"type": "object", "properties": {}}
            }))
            .unwrap()
        })
        .collect();
    ToolOwner {
        tools,
        instructions: Some(instructions.to_owned()),
        ..Default::default()
    }
}

async fn wire_tools(client: &RunningService<RoleClient, ()>) -> Vec<Tool> {
    // Use the wire request so a client-side catalogue cache cannot hide bridge behavior.
    let response = tokio::time::timeout(
        LIMIT,
        client.send_request(ClientRequest::ListToolsRequest(ListToolsRequest {
            method: Default::default(),
            params: None,
            extensions: Default::default(),
        })),
    )
    .await
    .expect("The bridge tool listing exceeded its fixture deadline")
    .unwrap();
    let ServerResult::ListToolsResult(result) = response else {
        panic!("The bridge did not return a tool catalogue");
    };
    result.tools
}

async fn duplex_client<S: ServerHandler + Send + Sync + 'static>(
    handler: S,
) -> (
    RunningService<RoleClient, ()>,
    RunningService<RoleServer, S>,
) {
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    let serving = tokio::spawn(async move { handler.serve(server_io).await.unwrap() });
    let client = tokio::time::timeout(LIMIT, ().serve(client_io))
        .await
        .unwrap()
        .unwrap();
    let server = tokio::time::timeout(LIMIT, serving).await.unwrap().unwrap();
    (client, server)
}

async fn duplex_bridge_client<S: ServerHandler + Send + Sync + 'static>(
    handler: S,
) -> (
    RunningService<RoleClient, ClientConfig>,
    RunningService<RoleServer, S>,
) {
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    let serving = tokio::spawn(async move { handler.serve(server_io).await.unwrap() });
    let client = tokio::time::timeout(LIMIT, client_config().serve(client_io))
        .await
        .unwrap()
        .unwrap();
    let server = tokio::time::timeout(LIMIT, serving).await.unwrap().unwrap();
    (client, server)
}

#[tokio::test]
async fn tool_listing_refreshes_replaced_owner_before_any_tool_call() {
    let (_temp, state) = state();
    let _lease = owner_lease(&state);
    let original = owner_with_catalogue(&["previous_tool"], "Original owner instructions");
    let original_tools = original.tools.clone();
    let (old, _, old_calls, old_inits) =
        fixture_owner_with_handler(&state, TEST_TOKEN, None, original).await;
    let session = tokio::time::timeout(LIMIT, BridgeSession::attach(&state))
        .await
        .unwrap()
        .unwrap();
    let bridge = Arc::new(Bridge::new(Arc::clone(&state), session));
    let (client, server) = duplex_client(Arc::clone(&bridge)).await;
    assert_eq!(
        client.peer_info().unwrap().instructions.as_deref(),
        Some("Original owner instructions")
    );
    assert_eq!(wire_tools(&client).await, original_tools);

    let replacement = owner_with_catalogue(
        &["replacement_read", "replacement_write"],
        "Replacement owner instructions",
    );
    let replacement_tools = replacement.tools.clone();
    let (_replacement, _, replacement_calls, replacement_inits) = fixture_owner_with_handler(
        &state,
        "synthetic-replacement-owner-0123456789",
        None,
        replacement,
    )
    .await;
    // Keep the old HTTP owner healthy: the new private discovery record must trigger refresh.
    assert!(!old.task.is_finished());
    let (first, second, third, fourth) = tokio::join!(
        wire_tools(&client),
        wire_tools(&client),
        wire_tools(&client),
        wire_tools(&client),
    );
    for tools in [first, second, third, fourth] {
        assert_eq!(
            tools, replacement_tools,
            "tools/list returned the previous owner's capabilities"
        );
    }
    let discovered = tokio::time::timeout(
        LIMIT,
        client.discover(RequestMetaObject::with_client_context(
            ProtocolVersion::V_2026_07_28,
            Implementation::from_build_env(),
            ClientCapabilities::default(),
        )),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        discovered.instructions.as_deref(),
        Some("Replacement owner instructions")
    );
    assert_eq!(wire_tools(&client).await, replacement_tools);
    assert_eq!(old_inits.load(Ordering::Relaxed), 1);
    assert_eq!(replacement_inits.load(Ordering::Relaxed), 1);
    assert_eq!(old_calls.load(Ordering::Relaxed), 0);
    assert_eq!(replacement_calls.load(Ordering::Relaxed), 0);
    client.cancel().await.unwrap();
    server.cancel().await.unwrap();
}

include!("bridge_recovery/wait_budget.rs");

#[tokio::test]
async fn rotated_owner_reconnects_concurrent_calls_and_retries_the_racing_401_once() {
    let (_temp, state) = state();
    let _lease = owner_lease(&state);
    let control = Arc::new(Control::default());
    let (old, old_record, old_calls, _) =
        fixture_owner(&state, TEST_TOKEN, Some(Arc::clone(&control))).await;
    let bridge = Arc::new(bridge_for(Arc::clone(&state), &old, old_record).await);
    let caller = Arc::clone(&bridge);
    let racing = tokio::spawn(async move {
        caller
            .forward(call("race"), Some(Instant::now() + LIMIT))
            .await
    });
    tokio::time::timeout(LIMIT, control.arrived.notified())
        .await
        .unwrap();
    let (_replacement, _, new_calls, new_inits) =
        fixture_owner(&state, "synthetic-replacement-owner-0123456789", None).await;
    let mut concurrent = tokio::task::JoinSet::new();
    for _ in 0..4 {
        let caller = Arc::clone(&bridge);
        concurrent.spawn(async move {
            caller
                .forward(call("parallel"), Some(Instant::now() + LIMIT))
                .await
        });
    }
    control.release.notify_one();
    let answer = racing.await.unwrap();
    assert!(answer.is_ok(), "{answer:?}");
    while let Some(answer) = concurrent.join_next().await {
        let answer = answer.unwrap();
        assert!(answer.is_ok(), "{answer:?}");
    }
    assert_eq!(new_inits.load(Ordering::Relaxed), 1);
    assert_eq!(new_calls.load(Ordering::Relaxed), 5);
    assert_eq!(control.posts.load(Ordering::Relaxed), 1);
    assert_eq!(old_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn lost_acknowledgement_does_not_replay_and_the_next_call_reconnects() {
    let (_temp, state) = state();
    let _lease = owner_lease(&state);
    let control = Arc::new(Control {
        lose_reply: true,
        ..Default::default()
    });
    let (old, old_record, old_calls, _) =
        fixture_owner(&state, TEST_TOKEN, Some(Arc::clone(&control))).await;
    let bridge = bridge_for(Arc::clone(&state), &old, old_record).await;
    let response = bridge
        .forward(
            call("mutation"),
            Some(Instant::now() + Duration::from_secs(2)),
        )
        .await;
    let error = response.unwrap_err();
    assert!(
        matches!(error.message.as_ref(), REQUEST_FAILED | REQUEST_TIMED_OUT),
        "{error:?}"
    );
    assert_eq!(old_calls.load(Ordering::Relaxed), 1);
    assert_eq!(control.posts.load(Ordering::Relaxed), 1);
    assert!(bridge.current().unwrap().is_none());
    let (_replacement, _, calls, inits) =
        fixture_owner(&state, "synthetic-replacement-owner-0123456789", None).await;
    assert!(
        bridge
            .forward(call("next"), Some(Instant::now() + LIMIT))
            .await
            .is_ok()
    );
    assert_eq!(inits.load(Ordering::Relaxed), 1);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
