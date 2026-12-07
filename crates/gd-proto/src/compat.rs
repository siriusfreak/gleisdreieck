//! Compatibility harness (docs/DESIGN-v3-daemon.md §4.11): decodes payloads of any protocol version with the
//! **current** types, by method name. Used by the golden tests of this crate over `fixtures/proto/<version>/`
//! ("the current daemon serves all historical plugin goldens; the current plugin decodes all historical daemon
//! goldens") and available to gd-daemon / plugin tests that replay those goldens through their own dispatch.
//!
//! "Decodes" means: the JSON deserialises into the current Rust type (unknown fields ignored, unknown enum variants
//! mapped to `Unknown`, missing fields defaulted). The canonical re-encoding is returned so callers can compare.

use crate::events::{EventFrame, decode_events};
use crate::methods::{ALL, Method, MethodInfo};
use crate::{EventsPage, WireRequest, WireResponse};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Decode `json` as `T` and re-encode it.
fn roundtrip<T: DeserializeOwned + Serialize>(json: &str) -> Result<Value, String> {
    let v: T = serde_json::from_str(json).map_err(|e| e.to_string())?;
    serde_json::to_value(&v).map_err(|e| e.to_string())
}

macro_rules! by_name {
    ($($m:path),* $(,)?) => {
        /// Decodes the params JSON of method `name` with the current type and re-encodes it. `None` for a method
        /// this build does not know.
        pub fn params_roundtrip(name: &str, json: &str) -> Option<Result<Value, String>> {
            $( if name == <$m as Method>::NAME { return Some(roundtrip::<<$m as Method>::Params>(json)); } )*
            None
        }

        /// Decodes the reply JSON (`r`) of method `name` with the current type and re-encodes it. `None` for a
        /// method this build does not know.
        pub fn reply_roundtrip(name: &str, json: &str) -> Option<Result<Value, String>> {
            $( if name == <$m as Method>::NAME { return Some(roundtrip::<<$m as Method>::Reply>(json)); } )*
            None
        }
    };
}

crate::for_each_method!(by_name);

/// The catalogue entry of `name`.
pub fn method_info(name: &str) -> Option<&'static MethodInfo> {
    ALL.iter().find(|m| m.name == name)
}

/// A request payload decoded with the current types.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedRequest {
    /// Method name.
    pub method: String,
    /// `d`.
    pub d: u32,
    /// `x`.
    pub x: u32,
    /// Canonical re-encoding of the params.
    pub params: Value,
}

/// Decodes a request payload (`{"m","d","x","p"}`) of any version: the method must exist in this build and its
/// params must decode.
pub fn check_request(payload: &[u8]) -> Result<CheckedRequest, String> {
    let req: WireRequest<'_> = serde_json::from_slice(payload).map_err(|e| format!("envelope: {e}"))?;
    let params = params_roundtrip(req.m, req.p.get())
        .ok_or_else(|| format!("unknown method {:?}", req.m))?
        .map_err(|e| format!("{} params: {e}", req.m))?;
    Ok(CheckedRequest { method: req.m.to_string(), d: req.d, x: req.x, params })
}

/// A response payload decoded with the current types.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedReply {
    /// `g`, `ag`, `e`.
    pub meta: crate::ReplyMeta,
    /// Canonical re-encoding of `r` (`Null` when absent), or the error.
    pub result: Result<Value, crate::RpcError>,
}

/// Decodes a response payload of method `method` (`{"g","ag","e","r"|"err"}`) of any version.
pub fn check_reply(method: &str, payload: &[u8]) -> Result<CheckedReply, String> {
    let resp: WireResponse<'_> = serde_json::from_slice(payload).map_err(|e| format!("envelope: {e}"))?;
    let meta = crate::ReplyMeta::of(&resp);
    if let Some(err) = resp.err {
        return Ok(CheckedReply { meta, result: Err(err) });
    }
    let raw = resp.r.map_or("null", |r| r.get());
    let r = reply_roundtrip(method, raw)
        .ok_or_else(|| format!("unknown method {method:?}"))?
        .map_err(|e| format!("{method} reply: {e}"))?;
    Ok(CheckedReply { meta, result: Ok(r) })
}

/// Decodes one event item (an [`EventFrame`]); unknown kinds decode to `Event::Unknown` (`tag() == "Unknown"`).
pub fn check_event(json: &[u8]) -> Result<EventFrame, String> {
    serde_json::from_slice(json).map_err(|e| e.to_string())
}

/// Decodes an `events.poll` page item by item; errors only when the page envelope itself is broken. Returns the
/// number of decoded, unknown and malformed items.
pub fn check_events_page(json: &[u8]) -> Result<(usize, usize, usize), String> {
    let page: EventsPage = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let d = decode_events(&page);
    Ok((d.frames.len(), d.unknown, d.malformed))
}

/// Object keys whose values are maps with arbitrary keys (not structs): [`with_unknown_fields`] leaves them alone.
pub const MAP_KEYS: &[&str] = &["written"];

/// `v` with an extra unknown field (`"zz_future": {"a": [1, "x", null]}`) in every JSON object, recursively (except
/// inside the map-valued keys of [`MAP_KEYS`]): what a newer peer may send (§4.11).
pub fn with_unknown_fields(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = serde_json::Map::new();
            for (k, val) in m {
                let val = if MAP_KEYS.contains(&k.as_str()) { val.clone() } else { with_unknown_fields(val) };
                out.insert(k.clone(), val);
            }
            out.insert("zz_future".into(), serde_json::json!({"a": [1, "x", null]}));
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(with_unknown_fields).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_method_has_both_roundtrips() {
        for m in ALL {
            assert!(params_roundtrip(m.name, "{}").is_some(), "{}", m.name);
            assert!(reply_roundtrip(m.name, "null").is_some(), "{}", m.name);
        }
        assert!(params_roundtrip("no.such", "{}").is_none());
        assert_eq!(method_info("hello").map(|m| m.bootstrap), Some(true));
    }

    #[test]
    fn every_params_type_accepts_an_empty_object() {
        // §4.11: all params are defaultable, so an old client that omits a newer field still decodes.
        for m in ALL {
            let v = params_roundtrip(m.name, "{}").unwrap();
            assert!(v.is_ok(), "{}: {v:?}", m.name);
        }
    }

    #[test]
    fn request_and_reply_checks() {
        let mut out = Vec::new();
        crate::encode_request::<crate::methods::Ping>(7, &crate::methods::NoParams {}, 0, 0, &mut out).unwrap();
        let r = check_request(&out[crate::HEADER_LEN..]).unwrap();
        assert_eq!(r.method, "ping");
        assert!(check_request(br#"{"m":"no.such","p":{}}"#).unwrap_err().contains("unknown method"));
        assert!(check_request(br#"{"m":"ping"}"#).unwrap_err().contains("envelope"));
        let c = check_reply("ping", br#"{"g":1,"r":{"now_ms":5,"later":true}}"#).unwrap();
        assert_eq!(c.meta.g, 1);
        assert_eq!(c.result, Ok(serde_json::json!({"now_ms": 5})));
        let c = check_reply("cancel", br#"{"e":3}"#).unwrap();
        assert_eq!(c.result, Ok(Value::Null));
        let c = check_reply("ping", br#"{"err":{"code":"warp_core_breach","msg":"x"}}"#).unwrap();
        assert_eq!(c.result.unwrap_err().code, crate::ErrorCode::Unknown);
    }

    #[test]
    fn unknown_fields_are_added_everywhere_but_maps() {
        let v = serde_json::json!({"a": [{"b": 1}], "written": {"x": 1}});
        let w = with_unknown_fields(&v);
        assert!(w["zz_future"].is_object());
        assert!(w["a"][0]["zz_future"].is_object());
        assert!(w["written"].get("zz_future").is_none());
    }
}
