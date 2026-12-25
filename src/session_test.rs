//! 用 SDK 帧模拟管理端，确保同步、分页、额度差分和页面字段使用一致的账号标识。
use super::*;
use gateway_plugin_sdk::{
    CallContext, Frame, Handshake, Message, PROTOCOL_VERSION, ResolvedCallBudgets, Stage,
    client::{read_frame, write_frame},
};
use serde_json::{Value, json};
use std::time::Duration;

fn fixture(method: &str, input: &[u8], now: i64) -> Value {
    match method {
        "host.usage.records.scan" => {
            json!({"batch":{"observation":{"generated_at_ms":now},"complete":true,"items":[{
                "kind":"record", "value":{
                    "id":"r", "routing_group_refs":[], "recovered":false,
                    "request_counted":true, "usage_counted":true,
                    "data":{
                        "client_key_ref":"k", "account_ref":"a", "model":"m",
                        "protocol":"openai", "operation":"generate", "endpoint":"responses",
                        "client_transport":"http", "started_at_ms":now-2000,
                        "completed_at_ms":now-1000, "outcome":"succeeded",
                        "tokens":{"total_tokens":"400"}, "cost":{"kind":"known","source":"calculated","currency":"USD","amount":"0.25"}
                    }
                }
            }]}})
        }
        "host.data.quota.details" => {
            let query: Value = serde_json::from_slice(input).unwrap();
            if query["account_id"] == "empty" {
                return json!({"schema_version":1,"account_id":"empty","observed_at_ms":now,"limit_reached":true,"windows":[
                    {"key":"primary","group":"shortTerm","label":"5h","limit_id":"codex",
                     "window_seconds":18000,"reset_at_ms":now+50000,"limit_reached":true}
                ]});
            }
            json!({"schema_version":1,"account_id":"a","observed_at_ms":now,"limit_reached":false,"windows":[
                {"key":"primary","group":"shortTerm","label":"5h","limit_id":"codex",
                 "window_seconds":18000,"used_percent":25,"reset_at_ms":now+50000,"limit_reached":false},
                {"key":"secondary","group":"shortTerm","label":"周","limit_id":"codex",
                 "window_seconds":604800,"used_percent":25,"reset_at_ms":now+60000,"limit_reached":false}
            ]})
        }
        "host.data.quota.history" => {
            let query: Value = serde_json::from_slice(input).unwrap();
            if query["cursor"].is_null() {
                return json!({"schema_version":1,"samples":[],"next_cursor":"next"});
            }
            assert_eq!(query["cursor"], "next");
            let base = if query["window_key"] == "primary" {
                5
            } else {
                20
            };
            json!({"schema_version":1,"samples":[
                {"observed_at_ms":now-1000,"used_percent":25,"reset_at_ms":now+50000},
                {"observed_at_ms":now-3000,"used_percent":base,"reset_at_ms":now+50000}
            ]})
        }
        _ => panic!("常规同步出现额外回调 {method}"),
    }
}

#[tokio::test]
async fn management_reads_history_without_upstream_refresh() {
    let (mut host, io) = tokio::io::duplex(65536);
    let task = tokio::spawn(async move {
        let (r, w) = tokio::io::split(io);
        let session = PluginSession::accept(r, w, SessionConfig::default())
            .await
            .unwrap();
        session.run(plugin().unwrap()).await.unwrap();
    });
    let manifest = Manifest::from_author_slice(MANIFEST).unwrap();
    let handshake = Handshake {
        protocol_version: PROTOCOL_VERSION,
        artifact_sha256: "a".repeat(64),
        plugin_id: manifest.plugin_id().unwrap(),
        instance_id: "test".into(),
        generation: 1,
        incarnation: "local".into(),
        configuration: json!({}),
        contributes: manifest.contributes,
    };
    write_frame(&mut host, &Frame::control(Message::Hello { handshake }))
        .await
        .unwrap();
    let Message::Ready { call_budgets, .. } = read_frame(&mut host).await.unwrap().message else {
        panic!("握手失败")
    };
    let budgets = ResolvedCallBudgets::resolve(&call_budgets).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let mut saved = Value::Null;
    for (id, path, body) in [
        (1, "api/sync", json!({})),
        (3, "api/quota", json!({"account_id":"a"})),
        (5, "api/preview", json!({"account_id":"a"})),
        (
            7,
            "api/settings",
            json!({"settings":{"groups":["g"],"ids":[],"plans":[],"status":"enabled","model":"","days":14,"interval":5,"auto":true},"version":null}),
        ),
        (9, "api/quota", json!({"account_id":"empty"})),
    ] {
        let context = CallContext {
            request: None,
            call_id: id,
            instance_id: "test".into(),
            generation: 1,
            incarnation: "local".into(),
            stage: Stage::Management,
            timeout_ms: budgets.budget(Stage::Management).as_millis() as u64,
            resource_stream: false,
            resource_scope_id: "test".into(),
            request_id: None,
            attempt_id: None,
            account_id: None,
            credential_revision: None,
        };
        let params =
            json!({"method":"POST","path":path,"query":"","content_type":"application/json"});
        write_frame(
            &mut host,
            &Frame {
                message: Message::Call {
                    id,
                    method: "management.handle".into(),
                    context,
                    params,
                },
                payload: serde_json::to_vec(&body).unwrap(),
            },
        )
        .await
        .unwrap();
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut host))
                .await
                .unwrap()
                .unwrap();
            let reply = match frame.message {
                Message::Suspend { .. } | Message::CallbackConsumed { .. } => continue,
                Message::Resume { id, epoch } => Frame::control(Message::Resumed { id, epoch }),
                Message::Callback { id, method, .. } if method == "host.state.get" => {
                    Frame::control(Message::Result {
                        id,
                        result: json!({"record":saved}),
                    })
                }
                Message::Callback {
                    id, method, params, ..
                } if method == "host.state.put" => {
                    saved = json!({"value":params["value"],"version":1,"schema_version":1});
                    Frame::control(Message::Result {
                        id,
                        result: json!({"version":1}),
                    })
                }
                Message::Callback { id, method, .. } if method == "host.log" => {
                    Frame::control(Message::Result {
                        id,
                        result: json!({"recorded":true}),
                    })
                }
                Message::Callback { id, method, .. } => Frame {
                    message: Message::Result {
                        id,
                        result: json!({}),
                    },
                    payload: serde_json::to_vec(&fixture(&method, &frame.payload, now)).unwrap(),
                },
                Message::Result { result, .. } => {
                    let data: Value = serde_json::from_slice(&frame.payload).unwrap();
                    assert_eq!(result["status"], 200, "{data}");
                    if id == 1 {
                        assert_eq!(data["hours"]["a"][0][2], 400);
                    } else if id == 5 {
                        assert_eq!(data["hours"][0][2], 400);
                        assert_eq!(data["hours"][0][3], 0.25);
                        assert_eq!(data["short"]["capacityUsd"], 1.25);
                        assert_eq!(data["short"]["sampleCost"], json!({"total":1,"missing":0}));
                    } else if id == 9 {
                        assert_eq!(data["short"]["remainingUsd"], 0.0);
                        assert!(data["short"]["capacityUsd"].is_null());
                    } else if id == 7 {
                        assert_eq!(data["version"], 1);
                        assert_eq!(saved["value"]["days"], 14);
                    } else {
                        assert_eq!(data["short"]["remainingUsd"], 0.9375);
                        assert_eq!(data["week"]["remainingUsd"], 3.75);
                        assert_eq!(data["week"]["capacityUsd"], 5.0);
                        assert!(data["hours"].is_null());
                    }
                    break;
                }
                other => panic!("未预期消息 {other:?}"),
            };
            write_frame(&mut host, &reply).await.unwrap();
        }
    }
    task.abort();
}
