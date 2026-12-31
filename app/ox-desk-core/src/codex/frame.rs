//! The direction of an RPC frame depends on both the method and the presence of an ID.
//! Client and server request IDs occupy independent namespaces.
use super::activity::Activity;
use super::{
    names::{Method, Notice, ServerMethod},
    reply::Reply,
};
use serde::Deserialize;
use serde_json::{Value, from_value};
use std::io;

pub use crate::runtime::RequestId;

#[derive(Debug, Deserialize)]
pub struct RpcError {
    /// OX could not decode a successful reply. The operation may have taken effect.
    #[serde(skip)]
    pub invalid_reply: bool,
    pub code: i64,
    pub message: String,
    #[serde(default)]
    pub data: Option<Value>,
}

#[derive(Debug)]
pub enum Frame {
    Activity(Activity),
    InvalidNotice {
        method: Notice,
        reason: String,
    },
    Reply {
        id: RequestId,
        result: Result<Reply, RpcError>,
    },
    Ask(super::ask::Ask),
    Notice(super::notice::Notification),
    Unknown {
        method: String,
        id: Option<RequestId>,
        params: Value,
    },
}

pub(crate) enum ReplyTarget {
    Method(Method),
    GuardianPage { before: Option<String> },
}

impl ReplyTarget {
    fn method(&self) -> Method {
        match self {
            Self::Method(m) => *m,
            Self::GuardianPage { .. } => Method::Read,
        }
    }
}

impl Frame {
    pub fn decode(
        line: &[u8],
        lookup: impl FnOnce(&RequestId) -> Option<Method>,
    ) -> io::Result<Self> {
        Self::decode_inner(
            serde_json::from_slice(line)?,
            |id| lookup(id).map(ReplyTarget::Method),
            false,
        )
    }

    #[cfg(test)]
    pub(crate) fn decode_local(
        line: &[u8],
        lookup: impl FnOnce(&RequestId) -> Option<Method>,
    ) -> io::Result<Self> {
        Self::decode_inner(
            serde_json::from_slice(line)?,
            |id| lookup(id).map(ReplyTarget::Method),
            true,
        )
    }

    pub(crate) fn decode_local_reply(
        line: &[u8],
        lookup: impl FnOnce(&RequestId) -> Option<ReplyTarget>,
    ) -> io::Result<Self> {
        Self::decode_inner(serde_json::from_slice(line)?, lookup, true)
    }

    pub(crate) fn decode_local_stream(
        reader: impl io::Read,
        lookup: impl FnOnce(&RequestId) -> Option<ReplyTarget>,
    ) -> io::Result<Self> {
        Self::decode_inner(serde_json::from_reader(reader)?, lookup, true)
    }

    fn decode_inner(
        mut object: serde_json::Map<String, Value>,
        lookup: impl FnOnce(&RequestId) -> Option<ReplyTarget>,
        local: bool,
    ) -> io::Result<Self> {
        let id = object
            .remove("id")
            .map(from_value::<RequestId>)
            .transpose()?;
        if let Some(method) = object.remove("method") {
            let method: String = from_value(method)?;
            let mut params = object.remove("params").unwrap_or(Value::Null);
            if local
                && id.is_none()
                && Notice::parse(&method) == Some(Notice::ThreadStarted)
                && let Some(row) = params.get_mut("thread")
            {
                super::history::enrich_local_thread(row);
            }
            return match id {
                Some(id) => Ok(match ServerMethod::parse(&method) {
                    Some(method) => Self::Ask(super::ask::Ask::decode(id, method, params)),
                    None => Self::Unknown {
                        id: Some(id),
                        method,
                        params,
                    },
                }),
                None => Ok(match Notice::parse(&method) {
                    Some(method) if Activity::handles(method) => {
                        match Activity::decode(method, params) {
                            Ok(activity) => Self::Activity(activity),
                            Err(error) => Self::InvalidNotice {
                                method,
                                reason: error.to_string(),
                            },
                        }
                    }
                    Some(method) => match super::notice::Notification::decode(method, params) {
                        Ok(notice) => Self::Notice(notice),
                        Err(error) => Self::InvalidNotice {
                            method,
                            reason: error.to_string(),
                        },
                    },
                    None => Self::Unknown {
                        id: None,
                        method,
                        params,
                    },
                }),
            };
        }
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid Codex RPC reply");
        let id = id.ok_or_else(invalid)?;
        let target = lookup(&id);
        let method = target.as_ref().map(ReplyTarget::method);
        let result = match (object.remove("result"), object.remove("error")) {
            (Some(mut value), None) => {
                if local {
                    match method {
                        Some(Method::List) => {
                            if let Some(rows) = value.get_mut("data").and_then(Value::as_array_mut)
                            {
                                for row in rows {
                                    super::history::enrich_local_thread(row);
                                }
                            }
                        }
                        Some(
                            Method::Read
                            | Method::Rollback
                            | Method::Resume
                            | Method::ThreadStart
                            | Method::Fork,
                        ) => {
                            if let Some(row) = value.get_mut("thread") {
                                super::history::enrich_local_thread(row);
                            }
                        }
                        _ => (),
                    }
                }
                let reply = match target {
                    Some(ReplyTarget::GuardianPage { before }) => {
                        guardian_page(value, before.as_deref())
                    }
                    _ => Reply::decode(method, value),
                };
                reply.map_err(|err| RpcError {
                    invalid_reply: true,
                    code: -32603,
                    message: format!(
                        "Invalid response for {}: {err}",
                        method.map_or("unknown request", Method::as_str)
                    ),
                    data: None,
                })
            }
            (None, Some(error)) => Err(from_value(error)?),
            _ => return Err(invalid()),
        };
        Ok(Self::Reply { id, result })
    }
}

fn guardian_page(value: Value, before: Option<&str>) -> serde_json::Result<Reply> {
    let thread = &value["thread"];
    if !super::guardian::is_guardian(thread) {
        return Err(serde_json::Error::io(io::Error::other(
            "Codex no longer identifies this thread as a Guardian review",
        )));
    }
    let fallback = if thread["turns"].as_array().is_none_or(Vec::is_empty) {
        Some(super::guardian::journal_page(thread, before).map_err(serde_json::Error::io)?)
    } else {
        None
    };
    let Reply::Read(read, native) = Reply::decode(Some(Method::Read), value)? else {
        unreachable!()
    };
    let page = match (fallback, native) {
        (Some(page), _) => page,
        (None, Some(page)) => {
            super::guardian::page_from_api(page, before).map_err(serde_json::Error::io)?
        }
        _ => unreachable!(),
    };
    Ok(Reply::Read(read, Some(page)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_requests_keep_the_exact_reply_id() {
        let frame =
            Frame::decode(br#"{"id":"2","method":"future/ask","params":{}}"#, |_| None).unwrap();
        assert!(
            matches!(frame, Frame::Unknown { id: Some(RequestId::Text(ref s)), .. } if s == "2")
        );
        let reply = Frame::decode(br#"{"id":2,"result":null}"#, |_| None).unwrap();
        assert!(matches!(
            reply,
            Frame::Reply {
                id: RequestId::Number(2),
                result: Ok(Reply::Unknown(Value::Null))
            }
        ));
        assert!(Frame::decode(br#"{"id":2}"#, |_| None).is_err());
    }
}
