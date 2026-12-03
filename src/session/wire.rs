//! Stable JSON for session types whose upstream serde feature is disabled.

use grammers_session::types::{
    ChannelKind, ChannelState, DcOption, PeerAuth, PeerInfo, UpdatesState,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::net::{SocketAddrV4, SocketAddrV6};

#[derive(Serialize, Deserialize)]
#[serde(remote = "DcOption")]
struct DcOptionWire {
    id: i32,
    ipv4: SocketAddrV4,
    ipv6: SocketAddrV6,
    #[serde(default, with = "auth_key")]
    auth_key: Option<[u8; 256]>,
}

mod auth_key {
    use super::*;
    use serde::de::Error as _;

    pub(super) fn serialize<S: Serializer>(
        key: &Option<[u8; 256]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        key.as_ref()
            .map(|bytes| crate::lowercase_hex(bytes))
            .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<[u8; 256]>, D::Error> {
        const INVALID: &str = "Expected a 256-byte hexadecimal key";
        let Some(value) =
            Option::<String>::deserialize(deserializer).map_err(|_| D::Error::custom(INVALID))?
        else {
            return Ok(None);
        };
        if value.len() != 512 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(D::Error::custom(INVALID));
        }
        let digit = |byte: u8| {
            if byte.is_ascii_digit() {
                byte - b'0'
            } else {
                byte.to_ascii_lowercase() - b'a' + 10
            }
        };
        let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
        debug_assert!(remainder.is_empty());
        let mut key = [0; 256];
        for (byte, &[hi, lo]) in key.iter_mut().zip(pairs) {
            *byte = digit(hi) * 16 + digit(lo);
        }
        Ok(Some(key))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PeerInfo")]
enum PeerInfoWire {
    User {
        id: i64,
        #[serde(default, with = "peer_auth")]
        auth: Option<PeerAuth>,
        bot: Option<bool>,
        is_self: Option<bool>,
    },
    Chat {
        id: i64,
    },
    Channel {
        id: i64,
        #[serde(default, with = "peer_auth")]
        auth: Option<PeerAuth>,
        #[serde(default, with = "channel_kind")]
        kind: Option<ChannelKind>,
    },
}

mod peer_auth {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        auth: &Option<PeerAuth>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        auth.map(PeerAuth::hash).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PeerAuth>, D::Error> {
        Ok(Option::<i64>::deserialize(deserializer)?.map(PeerAuth::from_hash))
    }
}

mod channel_kind {
    use super::*;

    #[derive(Serialize, Deserialize)]
    #[serde(remote = "ChannelKind")]
    enum ChannelKindWire {
        Broadcast,
        Megagroup,
        Gigagroup,
        Community,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(transparent)]
    struct Kind(#[serde(with = "ChannelKindWire")] ChannelKind);

    pub(super) fn serialize<S: Serializer>(
        kind: &Option<ChannelKind>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        kind.map(Kind).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<ChannelKind>, D::Error> {
        Ok(Option::<Kind>::deserialize(deserializer)?.map(|kind| kind.0))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "UpdatesState")]
pub(super) struct UpdatesStateWire {
    pts: i32,
    qts: i32,
    date: i32,
    seq: i32,
    #[serde(with = "channels")]
    channels: Vec<ChannelState>,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ChannelState")]
struct ChannelStateWire {
    id: i64,
    pts: i32,
}

macro_rules! wire_list {
    ($module:ident, $native:ty, $wire:literal) => {
        pub(super) mod $module {
            use super::*;

            #[derive(Serialize)]
            #[serde(transparent)]
            struct WireRef<'a>(#[serde(with = $wire)] &'a $native);

            #[derive(Deserialize)]
            #[serde(transparent)]
            struct WireValue(#[serde(with = $wire)] $native);

            pub(in crate::session) fn serialize<S: Serializer>(
                values: &[$native],
                serializer: S,
            ) -> Result<S::Ok, S::Error> {
                serializer.collect_seq(values.iter().map(WireRef))
            }

            pub(in crate::session) fn deserialize<'de, D: Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Vec<$native>, D::Error> {
                Ok(Vec::<WireValue>::deserialize(deserializer)?
                    .into_iter()
                    .map(|wire| wire.0)
                    .collect())
            }
        }
    };
}
wire_list!(dc_options, DcOption, "DcOptionWire");
wire_list!(peer_infos, PeerInfo, "PeerInfoWire");
wire_list!(channels, ChannelState, "ChannelStateWire");
pub(super) use UpdatesStateWire as updates_state;

pub fn serialize_dc_options(options: &[DcOption]) -> serde_json::Result<Value> {
    dc_options::serialize(options, serde_json::value::Serializer)
}

pub fn deserialize_dc_options(value: Value) -> serde_json::Result<Vec<DcOption>> {
    dc_options::deserialize(value)
}

pub fn serialize_peer_infos(peers: &[PeerInfo]) -> serde_json::Result<Value> {
    peer_infos::serialize(peers, serde_json::value::Serializer)
}

pub fn deserialize_peer_infos(value: Value) -> serde_json::Result<Vec<PeerInfo>> {
    peer_infos::deserialize(value)
}

pub fn serialize_updates_state(state: &UpdatesState) -> serde_json::Result<Value> {
    UpdatesStateWire::serialize(state, serde_json::value::Serializer)
}

pub fn deserialize_updates_state(value: Value) -> serde_json::Result<UpdatesState> {
    UpdatesStateWire::deserialize(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dc_options_match_legacy_hex_and_socket_addresses() {
        let key = "ab09".repeat(128);
        let expected = format!(
            r#"[{{"id":2,"ipv4":"192.0.2.1:443","ipv6":"[2001:db8::1]:443","auth_key":"{key}"}},{{"id":4,"ipv4":"192.0.2.4:443","ipv6":"[2001:db8::4]:443","auth_key":null}}]"#
        );
        let mut input: Value = serde_json::from_str(&expected).unwrap();
        input[0]["auth_key"] = json!("aB09".repeat(128));
        input[1].as_object_mut().unwrap().remove("auth_key");
        let options = deserialize_dc_options(input).unwrap();
        assert_eq!(
            options[0].auth_key.unwrap(),
            std::array::from_fn(|i| if i % 2 == 0 { 0xab } else { 0x09 })
        );
        assert_eq!(options[1].auth_key, None);
        assert_eq!(
            serialize_dc_options(&options).unwrap().to_string(),
            expected
        );
        assert_eq!(
            deserialize_dc_options(serde_json::from_str(&expected).unwrap()).unwrap(),
            options
        );
    }

    #[test]
    fn dc_options_reject_invalid_keys_without_echoing_them() {
        for key in [
            "0".repeat(510),
            "0".repeat(514),
            "!".repeat(512),
            "é".repeat(256),
        ] {
            let input =
                json!([{"id":2,"ipv4":"192.0.2.1:443","ipv6":"[2001:db8::1]:443","auth_key":key}]);
            let err = deserialize_dc_options(input).unwrap_err().to_string();
            assert!(err.contains("256-byte hexadecimal key"));
            assert!(!err.contains(&key));
        }
    }

    #[test]
    fn peer_infos_keep_legacy_variant_tags_and_signed_access_hashes() {
        let expected = concat!(
            r#"[{"User":{"id":42,"auth":-9223372036854775808,"bot":false,"is_self":true}},"#,
            r#"{"Chat":{"id":71}},"#,
            r#"{"Channel":{"id":81,"auth":9223372036854775807,"kind":"Broadcast"}},"#,
            r#"{"Channel":{"id":82,"auth":null,"kind":"Megagroup"}},"#,
            r#"{"Channel":{"id":83,"auth":null,"kind":"Gigagroup"}},"#,
            r#"{"Channel":{"id":84,"auth":null,"kind":"Community"}},"#,
            r#"{"Channel":{"id":85,"auth":null,"kind":null}},"#,
            r#"{"User":{"id":86,"auth":null,"bot":null,"is_self":null}}]"#,
        );
        let mut input: Value = serde_json::from_str(expected).unwrap();
        input[6] = json!({"Channel":{"id":85}});
        input[7] = json!({"User":{"id":86}});
        let peers = deserialize_peer_infos(input).unwrap();
        assert_eq!(peers[0].auth(), Some(PeerAuth::from_hash(i64::MIN)));
        assert_eq!(peers[2].auth(), Some(PeerAuth::from_hash(i64::MAX)));
        assert_eq!(serialize_peer_infos(&peers).unwrap().to_string(), expected);
    }

    #[test]
    fn updates_state_keeps_legacy_fields_and_integer_widths() {
        let input = r#"{"pts":10,"qts":20,"date":-30,"seq":40,"channels":[{"id":9223372036854775807,"pts":-2147483648}]}"#;
        let state = deserialize_updates_state(serde_json::from_str(input).unwrap()).unwrap();
        assert_eq!(
            state.channels[0],
            ChannelState {
                id: i64::MAX,
                pts: i32::MIN
            }
        );
        assert_eq!(serialize_updates_state(&state).unwrap().to_string(), input);
        assert!(deserialize_updates_state(json!({"pts":10,"qts":20,"date":-30,"seq":40})).is_err());
    }
}
