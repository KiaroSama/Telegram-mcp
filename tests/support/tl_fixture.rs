use numera_telegram_mcp::tl::Schema;
use serde_json::Value;

pub fn decode_object(kind: &str, fields: &Value) -> Value {
    let schema = Schema::global();
    schema
        .decode(kind, &schema.encode_object(fields).unwrap())
        .unwrap()
}
