use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::borrow::Cow;

/// Longest ID, key or token in bytes, whether joining or sending.
pub const MAX_ID: usize = 256;

pub const OPEN: &str = r#"{"type":"OPEN"}"#;
pub const ID_TAKEN: &str = r#"{"type":"ID-TAKEN"}"#;
pub const INVALID_KEY: &str = r#"{"type":"ERROR","payload":{"msg":"Invalid key provided"}}"#;

pub const SERVER_FULL: &str =
    r#"{"type":"ERROR","payload":{"code":"server-full","msg":"The server is full"}}"#;

#[derive(Deserialize)]
pub struct Incoming<'a> {
    #[serde(rename = "type", borrow)]
    pub kind: Cow<'a, str>,
    #[serde(borrow, default)]
    pub dst: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub payload: Option<&'a RawValue>,
}

#[derive(Serialize)]
pub struct Outgoing<'a> {
    #[serde(rename = "type")]
    pub kind: &'a str,
    pub src: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<&'a RawValue>,
}

impl Outgoing<'_> {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("strings always serialize")
    }
}

pub fn is_relayed(kind: &str) -> bool {
    matches!(kind, "OFFER" | "ANSWER" | "CANDIDATE")
}
