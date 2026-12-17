#[derive(Default)]
struct WaitingControl {
    entered: Notify,
    release: Notify,
    cancelled: Notify,
    calls: AtomicUsize,
    completed: AtomicUsize,
}

struct WaitingOwner(Arc<WaitingControl>);

impl ServerHandler for WaitingOwner {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn call_tool(
        &self,
        _request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, rmcp::ErrorData> {
        self.0.calls.fetch_add(1, Ordering::Relaxed);
        self.0.entered.notify_one();
        tokio::select! {
            biased;
            () = context.ct.cancelled() => {
                self.0.cancelled.notify_one();
                Err(rmcp::ErrorData::internal_error("Synthetic owner cancelled", None))
            }
            () = self.0.release.notified() => {
                self.0.completed.fetch_add(1, Ordering::Relaxed);
                Ok(CallToolResult::success(vec![ContentBlock::text("owner completed once")]).into())
            }
        }
    }
}

struct WaitingFixture {
    _temporary: tempfile::TempDir,
    bridge: Arc<Bridge>,
    client: RunningService<RoleClient, ()>,
    server: RunningService<RoleServer, Arc<Bridge>>,
    owner: RunningService<RoleServer, WaitingOwner>,
    control: Arc<WaitingControl>,
}

impl WaitingFixture {
    async fn new() -> Self {
        Self::with_policy(None).await
    }

    async fn with_policy(policy: Option<Value>) -> Self {
        let (temporary, state) = state();
        let control = Arc::new(WaitingControl::default());
        let (remote, owner) = duplex_bridge_client(WaitingOwner(Arc::clone(&control))).await;
        let mut identity = record("http://127.0.0.1:1/mcp");
        if let Some(policy) = policy {
            identity["request_timeouts"] = policy;
        }
        state.write_json(DISCOVERY, &identity).unwrap();
        let bridge = Arc::new(Bridge::new(
            state,
            BridgeSession {
                remote,
                identity: DiscoveryIdentity(identity),
                tools: Vec::new(),
                instructions: None,
                stale: AtomicBool::new(false),
            },
        ));
        let (client, server) = duplex_client(Arc::clone(&bridge)).await;
        Self {
            _temporary: temporary,
            bridge,
            client,
            server,
            owner,
            control,
        }
    }

    fn context(&self, id: i64) -> RequestContext<RoleServer> {
        RequestContext::new(RequestId::Number(id), self.server.peer().clone())
    }

    async fn close(self) {
        self.client.cancel().await.unwrap();
        self.server.cancel().await.unwrap();
        self.owner.cancel().await.unwrap();
    }
}

const BUDGET_CASE_ENV: &str = "NUMERA_TELEGRAM_MCP_TEST_BRIDGE_BUDGET_CASE";

fn isolated_budget_cases(test: &str, cases: &[(&str, Option<&str>)]) {
    // Isolate process configuration; the parent test never changes its environment.
    let mut failures = Vec::new();
    for &(case, timeout) in cases {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(BUDGET_CASE_ENV, case)
            .env_remove("TELEGRAM_APPROVAL_BOT_TOKEN")
            .env_remove("TELEGRAM_APPROVAL_OWNER_IDS")
            .env_remove("TELEGRAM_APPROVAL_OWNER_ID")
            // A timeout setting without a configured bot must retain the 300s default.
            .env("TELEGRAM_APPROVAL_TIMEOUT_SECONDS", "5")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(timeout) = timeout {
            command.env("TELEGRAM_TOOL_TIMEOUT_SECONDS", timeout);
        } else {
            command.env_remove("TELEGRAM_TOOL_TIMEOUT_SECONDS");
        }
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("Bridge budget fixture child exceeded its deadline: {case}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        if !output.status.success() {
            failures.push(format!(
                "{case}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test(start_paused = true)]
async fn bridge_wait_budget_preserves_approval_long_calls_and_disabled_timeout() {
    let Ok(case) = std::env::var(BUDGET_CASE_ENV) else {
        isolated_budget_cases(
            "server::bridge::recovery_tests::bridge_wait_budget_preserves_approval_long_calls_and_disabled_timeout",
            &[
                ("nonbot-approval", None),
                ("long-tool", Some("600")),
                ("disabled-tool", Some("0")),
            ],
        );
        return;
    };
    let (wait, ordinary, export) = match case.as_str() {
        "nonbot-approval" => (200, json!(55.0), json!(120.0)),
        // A 600s ordinary budget can cover 550s of preflight, a 250s approval
        // wait, and another 550s after the owner resets the ordinary budget.
        "long-tool" => (1350, json!(600.0), json!(600.0)),
        "disabled-tool" => (2000, Value::Null, Value::Null),
        _ => panic!("Unknown isolated bridge budget fixture"),
    };
    let policy = json!({"version":1,"ordinary_seconds":ordinary,"export_seconds":export,"approval_seconds":300.0});
    assert_owner_wait(
        &case,
        wait,
        Some(policy),
        case != "disabled-tool",
        "mutation",
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn bridge_wait_budget_uses_the_attached_owner_policy() {
    let Ok(case) = std::env::var(BUDGET_CASE_ENV) else {
        isolated_budget_cases(
            "server::bridge::recovery_tests::bridge_wait_budget_uses_the_attached_owner_policy",
            &[
                ("owner-long-approval", None),
                ("owner-long-tool", None),
                ("owner-long-export", None),
                ("owner-disabled-tool", None),
                ("legacy-owner", None),
                ("unknown-policy-version", None),
                ("oversized-tool-policy", None),
                ("oversized-approval-policy", None),
                ("partial-policy", None),
            ],
        );
        return;
    };
    let (wait, policy, finite, tool) = match case.as_str() {
        "owner-long-approval" => (
            3000,
            Some(
                json!({"version":1,"ordinary_seconds":55.0,"export_seconds":120.0,"approval_seconds":3600.0}),
            ),
            true,
            "mutation",
        ),
        "owner-long-tool" => (
            1350,
            Some(
                json!({"version":1,"ordinary_seconds":600.0,"export_seconds":600.0,"approval_seconds":300.0}),
            ),
            true,
            "mutation",
        ),
        "owner-long-export" => (
            1350,
            Some(
                json!({"version":1,"ordinary_seconds":55.0,"export_seconds":600.0,"approval_seconds":300.0}),
            ),
            true,
            "export_secret_chat",
        ),
        "owner-disabled-tool" => (
            2000,
            Some(
                json!({"version":1,"ordinary_seconds":null,"export_seconds":null,"approval_seconds":300.0}),
            ),
            false,
            "mutation",
        ),
        "legacy-owner" => (2000, None, false, "mutation"),
        "unknown-policy-version" => (
            2000,
            Some(
                json!({"version":2,"ordinary_seconds":55.0,"export_seconds":120.0,"approval_seconds":300.0}),
            ),
            false,
            "mutation",
        ),
        "oversized-tool-policy" => (
            2000,
            Some(
                json!({"version":1,"ordinary_seconds":1e300,"export_seconds":1e300,"approval_seconds":300.0}),
            ),
            false,
            "mutation",
        ),
        "oversized-approval-policy" => (
            2000,
            Some(
                json!({"version":1,"ordinary_seconds":55.0,"export_seconds":120.0,"approval_seconds":1e300}),
            ),
            false,
            "mutation",
        ),
        "partial-policy" => (
            2000,
            Some(json!({"version":1,"ordinary_seconds":55.0})),
            false,
            "mutation",
        ),
        _ => panic!("Unknown isolated owner policy fixture"),
    };
    assert_owner_wait(&case, wait, policy, finite, tool).await;
}

async fn assert_owner_wait(
    case: &str,
    wait: u64,
    policy: Option<Value>,
    finite: bool,
    tool: &'static str,
) {
    let fixture = WaitingFixture::with_policy(policy).await;
    let mut operation = Box::pin(fixture.bridge.call_tool(call(tool), fixture.context(1)));
    assert!(futures_util::poll!(operation.as_mut()).is_pending());
    fixture.control.entered.notified().await;
    tokio::time::advance(Duration::from_secs(wait)).await;
    assert!(
        futures_util::poll!(operation.as_mut()).is_pending(),
        "The bridge abandoned a valid owner wait in case {case} after {wait}s"
    );
    fixture.control.release.notify_one();
    let response = tokio::time::timeout(LIMIT, operation)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(response, CallToolResponse::Complete(_)));
    assert_eq!(fixture.control.calls.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.control.completed.load(Ordering::Relaxed), 1);

    if !finite {
        // Disabling the ordinary budget must not disable bounded connection recovery.
        let lock = fixture.bridge.reconnect.lock().await;
        fixture
            .bridge
            .cached()
            .unwrap()
            .stale
            .store(true, Ordering::Release);
        let mut attachment = Box::pin(
            fixture
                .bridge
                .call_tool(call("never-dispatched"), fixture.context(2)),
        );
        assert!(futures_util::poll!(attachment.as_mut()).is_pending());
        tokio::time::advance(Duration::from_secs(120)).await;
        let result = futures_util::poll!(attachment.as_mut());
        assert!(
            matches!(result, std::task::Poll::Ready(Err(_))),
            "Disabled ordinary timeout also disabled the bridge attachment deadline"
        );
        assert_eq!(fixture.control.calls.load(Ordering::Relaxed), 1);
        drop(attachment);
        drop(lock);
    } else {
        // An enabled ordinary budget still bounds an owner that never replies.
        let mut stalled = Box::pin(
            fixture
                .bridge
                .call_tool(call("stalled-mutation"), fixture.context(2)),
        );
        assert!(futures_util::poll!(stalled.as_mut()).is_pending());
        fixture.control.entered.notified().await;
        tokio::time::advance(Duration::from_secs(7200)).await;
        assert!(
            matches!(
                futures_util::poll!(stalled.as_mut()),
                std::task::Poll::Ready(Err(_))
            ),
            "The bridge removed the finite owner request deadline"
        );
        assert_eq!(fixture.control.calls.load(Ordering::Relaxed), 2);
        assert_eq!(fixture.control.completed.load(Ordering::Relaxed), 1);
        drop(stalled);
    }
    fixture.close().await;
}

#[tokio::test(start_paused = true)]
async fn bridge_cancellation_reaches_the_owner_without_replaying_the_call() {
    let fixture = WaitingFixture::new().await;
    let context = fixture.context(1);
    let cancellation = context.ct.clone();
    let mut operation = Box::pin(fixture.bridge.call_tool(call("mutation"), context));
    assert!(futures_util::poll!(operation.as_mut()).is_pending());
    fixture.control.entered.notified().await;
    cancellation.cancel();
    let response = tokio::time::timeout(Duration::from_secs(1), operation)
        .await
        .expect("The bridge did not stop the cancelled request");
    assert!(response.is_err());
    tokio::time::timeout(Duration::from_secs(1), fixture.control.cancelled.notified())
        .await
        .expect("The owner did not receive cancellation of its pending request");
    assert_eq!(fixture.control.calls.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.control.completed.load(Ordering::Relaxed), 0);
    fixture.close().await;
}
