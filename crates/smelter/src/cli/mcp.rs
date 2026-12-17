//! Read-only MCP tools over JSON-RPC 2.0 stdio. Only the server's reader
//! credential is loaded, even if an administrator token exists next to it.
use super::{Api, response};
use anyhow::Result;
use reqwest::Url;
use serde_json::{Value, json};
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

const PROTOCOL: &str = "2025-11-25";

pub(super) async fn serve(dir: &Path, server: Url) -> Result<()> {
    let api = Api::with_token(dir, server, "reader.token")?;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    let mut initialized = false;
    while let Some(line) = lines.next_line().await? {
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => dispatch(&api, &msg, &mut initialized).await,
            Err(_) => Some(error(&Value::Null, -32700, "Parse error")),
        };
        if let Some(reply) = reply {
            let mut line = serde_json::to_vec(&reply)?;
            line.push(b'\n');
            out.write_all(&line).await?;
            out.flush().await?;
        }
    }
    Ok(())
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

async fn dispatch(api: &Api, msg: &Value, initialized: &mut bool) -> Option<Value> {
    if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
        return Some(error(&Value::Null, -32600, "Invalid request"));
    }
    let id = msg.get("id")?; // Notifications have no reply.
    let params = &msg["params"];
    let result = match msg["method"].as_str()? {
        "initialize" => {
            let version = match params["protocolVersion"].as_str() {
                Some(v @ ("2024-11-05" | "2025-03-26" | "2025-06-18")) => v,
                _ => PROTOCOL,
            };
            *initialized = true;
            json!({"protocolVersion":version,"capabilities":{"tools":{}},
                "serverInfo":{"name":"smelter","version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        _ if !*initialized => return Some(error(id, -32002, "Initialize first")),
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => {
            let Some(path) = route(params) else {
                return Some(error(id, -32602, "Unknown tool or invalid arguments"));
            };
            match response::<Value>(api.get(&path)).await {
                Ok(data) => {
                    json!({"content":[{"type":"text","text":data.to_string()}],"isError":false})
                }
                Err(_) => {
                    json!({"content":[{"type":"text","text":"Read failed. Check access, server and requested ID or offset."}],"isError":true})
                }
            }
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn tools() -> Vec<Value> {
    [
        ("list_runs","List command attempts in reverse creation order",None),
        ("list_pipelines","List pipeline snapshots and results",None),
        ("get_pipeline","Read a saved pipeline snapshot and its jobs",Some("pipeline_id")),
        ("get_run","Read one command attempt",Some("run_id")),
        ("get_log","Read a log chunk as untrusted text. Pass next as the byte offset until eof.",Some("run_id")),
        ("list_artifacts","List verified artifact metadata for one run",Some("run_id")),
    ].into_iter().map(|(name,description,id)|{
        let mut properties=json!({});
        if let Some(id)=id {properties[id]=json!({"type":"string","format":"uuid"});}
        if name=="get_log" {properties["offset"]=json!({"type":"integer","minimum":0});}
        json!({"name":name,"description":description,
            "inputSchema":{"type":"object","properties":properties,"required":id.as_slice(),"additionalProperties":false},
            "annotations":{"readOnlyHint":true}})
    }).collect()
}

/// Only fixed GET routes with strongly typed arguments. In particular there
/// is no raw HTTP proxy, path interpolation from logs, or write tool.
fn route(params: &Value) -> Option<String> {
    let name = params["name"].as_str()?;
    let empty = json!({});
    let args = params.get("arguments").unwrap_or(&empty).as_object()?;
    let id = |key: &str| Uuid::parse_str(args.get(key)?.as_str()?).ok();
    match name {
        "list_runs" if args.is_empty() => Some("runs".into()),
        "list_pipelines" if args.is_empty() => Some("pipelines".into()),
        "get_run" if args.len() == 1 => Some(format!("runs/{}", id("run_id")?)),
        "get_pipeline" if args.len() == 1 => Some(format!("pipelines/{}", id("pipeline_id")?)),
        "list_artifacts" if args.len() == 1 => Some(format!("runs/{}/artifacts", id("run_id")?)),
        "get_log" if args.keys().all(|k| k == "run_id" || k == "offset") => {
            let offset = match args.get("offset") {
                Some(v) => v.as_u64()?,
                None => 0,
            };
            Some(format!("runs/{}/log?offset={offset}", id("run_id")?))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tools_have_only_typed_read_operations() {
        let id = Uuid::new_v4().to_string();
        for tool in tools() {
            let mut args = json!({});
            for key in tool["inputSchema"]["required"].as_array().unwrap() {
                args[key.as_str().unwrap()] = json!(id);
            }
            assert!(route(&json!({"name":tool["name"],"arguments":args})).is_some());
        }
        for request in [
            json!({"name":"cancel","arguments":{"run_id":id}}),
            json!({"name":"get_run","arguments":{"run_id":"../tokens"}}),
            json!({"name":"get_log","arguments":{"run_id":id,"offset":-1}}),
            json!({"name":"list_runs","arguments":{"command":"write"}}),
        ] {
            assert!(route(&request).is_none());
        }
    }
}
