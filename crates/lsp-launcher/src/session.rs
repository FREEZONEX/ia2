use crate::{document::Workspace, query::QueryError};
use serde_json::{json, Value};
use std::process::ExitCode;

#[derive(Default)]
pub struct Session<'a> {
    initialized: bool,
    shutdown: bool,
    pub(super) workspace: Workspace<'a>,
}

#[derive(serde::Serialize)]
pub struct ResultPacket<'a> {
    pub(super) id: Value,
    jsonrpc: &'static str,
    result: crate::query::Answer<'a>,
}

pub enum Action<'a> {
    Result(ResultPacket<'a>),
    Exit(ExitCode),
    Reply(Vec<Value>),
}

fn error(id: &Value, code: i32, message: &str) -> Action<'static> {
    Action::Reply(vec![
        json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
    ])
}

impl<'a> Session<'a> {
    pub fn new(workspace: Workspace<'a>) -> Self {
        Self {
            workspace,
            ..Self::default()
        }
    }

    pub fn handle(&mut self, mut msg: Value) -> Action<'_> {
        let params = msg.get_mut("params").map(Value::take).unwrap_or_default();
        let id = &msg["id"];
        let method = msg["method"].as_str().unwrap_or_default();
        if msg["jsonrpc"] != "2.0"
            || method.is_empty()
            || !(id.is_null() || id.is_i64() || id.is_string())
        {
            return error(&Value::Null, -32600, "Invalid Request");
        }
        if id.is_null() {
            if method == "exit" {
                return Action::Exit(if self.shutdown {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                });
            }
            if !self.initialized || self.shutdown {
                return Action::Reply(vec![]);
            }
            return Action::Reply(self.workspace.notify(method, params).unwrap_or_default());
        }
        let result = match method {
            "initialize" if !self.initialized => {
                self.initialized = true;
                json!({
                    "serverInfo":{"name":"IA2 Structured Text","version":env!("CARGO_PKG_VERSION")},
                    "capabilities":{"positionEncoding":"utf-16","textDocumentSync":{"openClose":true,"change":1},
                    "documentSymbolProvider":true,"hoverProvider":true,"definitionProvider":true,
                    "referencesProvider":true,"documentHighlightProvider":true,
                    "completionProvider":{"resolveProvider":false}}
                })
            }
            _ if !self.initialized => return error(id, -32002, "Server not initialized"),
            _ if self.shutdown || method == "initialize" => {
                return error(id, -32600, "Invalid session state")
            }
            "shutdown" => {
                self.shutdown = true;
                Value::Null
            }
            "textDocument/documentSymbol"
            | "textDocument/hover"
            | "textDocument/definition"
            | "textDocument/references"
            | "textDocument/documentHighlight"
            | "textDocument/completion" => match self.workspace.query(method, &params) {
                Ok(result) => {
                    return Action::Result(ResultPacket {
                        id: msg["id"].take(),
                        jsonrpc: "2.0",
                        result,
                    })
                }
                Err(QueryError::Invalid(message)) => return error(id, -32602, message),
                Err(QueryError::TooManyLocations) => {
                    return error(id, -32803, "Too many locations for one response")
                }
            },
            _ => return error(id, -32601, "Method not found"),
        };
        Action::Reply(vec![json!({"jsonrpc":"2.0","id":id,"result":result})])
    }
}
