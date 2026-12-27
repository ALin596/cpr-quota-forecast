//! 用 SDK 帧模拟管理端，确保同步、分页、额度差分和页面字段使用一致的账号标识
use super::*;
use gateway_plugin_sdk::{
    CallContext, Frame, Handshake, Message, PROTOCOL_VERSION, ResolvedCallBudgets, Stage,
    client::{read_frame, write_frame},
};
use serde_json::{Value, json};
use std::time::Duration;

fn fixture(method: &str, input: &[u8], now: i64, round: usize) -> Value {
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
            // 短窗已重置，周窗仍处于原周期。重启后只返回新的百分比
            let short_used = if round == 4 { 3 } else { 0 };
            json!({"schema_version":1,"account_id":"a","observed_at_ms":now,"limit_reached":false,"windows":[
                {"key":"primary","group":"shortTerm","label":"5h","limit_id":"codex",
                 "window_seconds":18000,"used_percent":short_used,"reset_at_ms":now-500+18_000_000,"limit_reached":false},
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
            let (base, reset) = if query["window_key"] == "primary" {
                if round > 1 {
                    // 宿主清理上期样本后，重建和重启仍应能从已发布的快照继承容量
                    return json!({"schema_version":1,"samples":[]});
                }
                assert!(query["start_ms"].as_i64().unwrap() <= now - 3000);
                (5, now - 500)
            } else {
                (20, now + 60000)
            };
            json!({"schema_version":1,"samples":[
                {"observed_at_ms":now-1000,"used_percent":25,"reset_at_ms":reset,"plan_type":"plus"},
                {"observed_at_ms":now-3000,"used_percent":base,"reset_at_ms":reset,"plan_type":"plus"}
            ]})
        }
        _ => panic!("常规同步出现额外回调 {method}"),
    }
}

async fn start() -> (
    tokio::io::DuplexStream,
    tokio::task::JoinHandle<()>,
    ResolvedCallBudgets,
) {
    let (mut host, io) = tokio::io::duplex(65536);
    let task = tokio::spawn(async move {
        let (r, w) = tokio::io::split(io);
        let session = PluginSession::accept(r, w, SessionConfig::default())
            .await
            .unwrap();
        let app = plugin(session.handshake().configuration.clone()).unwrap();
        session.run(app).await.unwrap();
    });
    let manifest = Manifest::from_author_slice(MANIFEST).unwrap();
    let handshake = Handshake {
        protocol_version: PROTOCOL_VERSION,
        artifact_sha256: "a".repeat(64),
        plugin_id: manifest.plugin_id().unwrap(),
        instance_id: "test".into(),
        generation: 1,
        incarnation: "local".into(),
        configuration: json!({
            "monitor": { "webhook":true, "alerts": {
                "current":{"enabled":true,"threshold":2},
                "future":{"enabled":true,"threshold":3},
                "hours":6,"recovery":true
            }},
            "webhook":json!({"url":"https://example.invalid/notify","method":"POST",
                "query":{},"headers":{},"format":"text","body":"{{event}} {{hours}} {{alertUsd}}"}).to_string()
        }),
        contributes: manifest.contributes,
    };
    write_frame(&mut host, &Frame::control(Message::Hello { handshake }))
        .await
        .unwrap();
    let Message::Ready { call_budgets, .. } = read_frame(&mut host).await.unwrap().message else {
        panic!("握手失败")
    };
    let budgets = ResolvedCallBudgets::resolve(&call_budgets).unwrap();
    (host, task, budgets)
}

#[tokio::test]
async fn maintenance_publishes_complete_snapshots_without_upstream_refresh() {
    let (mut host, mut task, mut budgets) = start().await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let mut saved = std::collections::HashMap::<String, Value>::new();
    let mut round = 0;
    let mut body_sent = false;
    let mut details = 0;
    let mut published = Value::Null;
    let mut pushes = Vec::new();
    for (id, path, mut body) in [
        (1, "maintenance", json!({})),
        (3, "api/snapshot", json!({})),
        (
            4,
            "api/forecast",
            json!({"settings":host::Settings::default()}),
        ),
        (5, "maintenance", json!({})),
        (
            7,
            "api/settings",
            json!({"settings":{"groups":["g"],"ids":[],"plans":[],"status":"enabled","model":"","days":14,"interval":0},"version":null}),
        ),
        (9, "api/sync", json!({})),
        (11, "api/snapshot", json!({})),
        (13, "api/rebuild", json!({})),
        (15, "maintenance", json!({})),
        (17, "api/snapshot", json!({})),
        (19, "api/sync", json!({})),
        (21, "maintenance", json!({})),
        (23, "api/snapshot", json!({})),
        (25, "maintenance", json!({})),
        (27, "api/snapshot", json!({})),
        (29, "api/sync", json!({})),
        (
            31,
            "api/forecast",
            json!({"settings":host::Settings::default(),"now":0}),
        ),
    ] {
        if id == 4 {
            body["now"] = published["now"].clone();
        }
        if id == 25 {
            // 升级前的快照有历史满额，但账号目录尚未区分启用开关和凭据状态
            saved.get_mut("snapshot").unwrap()["value"]["format"] = json!(5);
        }
        // 手动模式下重启仅恢复已持久化的版本，不扫描用量。
        if matches!(id, 15 | 21 | 25) {
            task.abort();
            (host, task, budgets) = start().await;
        }
        let stage = if path == "maintenance" {
            Stage::Maintenance
        } else {
            Stage::Management
        };
        // 宿主调用使用奇数帧号，测试步骤编号可以连续
        let call_id = id * 2 + 1;
        let context = CallContext {
            request: None,
            call_id,
            instance_id: "test".into(),
            generation: 1,
            incarnation: "local".into(),
            stage,
            timeout_ms: budgets.budget(stage).as_millis() as u64,
            resource_stream: false,
            resource_scope_id: "test".into(),
            request_id: None,
            attempt_id: None,
            account_id: None,
            credential_revision: None,
        };
        let params = if path == "maintenance" {
            json!({})
        } else {
            json!({"method":"POST","path":path,"query":"","content_type":"application/json"})
        };
        write_frame(
            &mut host,
            &Frame {
                message: Message::Call {
                    id: call_id,
                    method: if path == "maintenance" {
                        "plugin.reconcile"
                    } else {
                        "management.handle"
                    }
                    .into(),
                    context,
                    params,
                },
                payload: if path == "maintenance" {
                    vec![]
                } else {
                    serde_json::to_vec(&body).unwrap()
                },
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
                Message::Callback { id, method, .. } if method == "host.http.dispatch" => {
                    body_sent = false;
                    Frame::control(Message::Result {
                        id,
                        result: json!({"status":200,"headers":[],"version":"HTTP/1.1","body":{"kind":"handle","handle":"directory"},"session":false}),
                    })
                }
                Message::Callback { id, method, .. } if method == "host.http.body_read" => {
                    let eof = body_sent;
                    body_sent = true;
                    Frame {
                        message: Message::Result {
                            id,
                            result: json!({"eof":eof}),
                        },
                        payload: if eof {
                            vec![]
                        } else {
                            details = 0;
                            round += 1;
                            let name = if round == 4 {
                                "新账号名称"
                            } else {
                                "账号"
                            };
                            let status = if round == 3 { "error" } else { "normal" };
                            serde_json::to_vec(&json!({
                                "code": 200, "data": {"items": [
                                    {"id":"a","name":name,"planType":"plus","enabled":true,"status":status,"groups":[]},
                                    {"id":"empty","enabled":true,"status":"quota_exhausted","groups":[]}
                                ]}
                            }))
                            .unwrap()
                        },
                    }
                }
                Message::Callback {
                    id, method, params, ..
                } if method == "host.state.get" => Frame::control(Message::Result {
                    id,
                    result: json!({"record":saved.get(params["key"].as_str().unwrap())}),
                }),
                Message::Callback {
                    id, method, params, ..
                } if method == "host.state.put" => {
                    let key = params["key"].as_str().unwrap();
                    let previous = saved
                        .get(key)
                        .map(|record| record["version"].as_u64().unwrap());
                    assert_eq!(params["expected_version"], json!(previous));
                    // 分片已保存，切换索引时模拟宿主写入失败。
                    if round == 4 && key == "snapshot" {
                        Frame::control(Message::Result {
                            id,
                            result: json!({}),
                        })
                    } else {
                        let version = previous.unwrap_or(0) + 1;
                        saved.insert(
                            key.to_owned(),
                            json!({
                                "value":params["value"],"version":version,"schema_version":1
                            }),
                        );
                        Frame::control(Message::Result {
                            id,
                            result: json!({"version":version}),
                        })
                    }
                }
                Message::Callback { id, method, .. } if method == "host.http.do_stream" => {
                    pushes.push(String::from_utf8(frame.payload).unwrap());
                    Frame::control(Message::Result {
                        id,
                        result: json!({
                            "status":204,"http_version":"HTTP/1.1","headers":[],"stream":"push","trailers":[]
                        }),
                    })
                }
                Message::Callback { id, method, .. } if method == "host.http.stream_close" => {
                    Frame::control(Message::Result {
                        id,
                        result: json!({}),
                    })
                }
                Message::Callback { id, method, .. } if method == "host.log" => {
                    Frame::control(Message::Result {
                        id,
                        result: json!({"recorded":true}),
                    })
                }
                Message::Callback { id, method, .. } => {
                    if method == "host.data.quota.details" {
                        details += 1;
                    }
                    if method == "host.usage.records.scan" {
                        assert_eq!(details, 2, "费用扫描前应已获得所有账号的额度观测");
                    }
                    let mut value = fixture(&method, &frame.payload, now, round);
                    // 第二轮让一个账号返回无效数据，验证整个已发布版本不变。
                    if round == 2
                        && method == "host.data.quota.details"
                        && value["account_id"] == "empty"
                    {
                        value = Value::Null;
                    }
                    Frame {
                        message: Message::Result {
                            id,
                            result: json!({}),
                        },
                        payload: serde_json::to_vec(&value).unwrap(),
                    }
                }
                Message::Result { result, .. } => {
                    if path == "maintenance" {
                        assert_eq!(
                            round,
                            match id {
                                15 => 3,
                                21 | 25 => 4,
                                _ => 1,
                            }
                        );
                        break;
                    }
                    let data: Value = serde_json::from_slice(&frame.payload).unwrap();
                    if id == 9 {
                        assert_ne!(result["status"], 200);
                        break;
                    }
                    assert_eq!(result["status"], 200, "{data}");
                    match id {
                        3 => {
                            published = data["snapshot"].clone();
                            let row = &published["accounts"][0];
                            assert_eq!(row["hours"][0][2], 400);
                            assert_eq!(row["hours"][0][3], 0.25);
                            assert_eq!(row["short"]["capacityUsd"], 1.25);
                            assert_eq!(row["short"]["source"], "history");
                            assert_eq!(row["week"]["sampleCost"], json!({"total":1,"missing":0}));
                            assert_eq!(row["short"]["remainingUsd"], 1.25);
                            assert!(row["short"]["usedUsd"].is_null());
                            assert_eq!(row["week"]["remainingUsd"], 3.75);
                            assert_eq!(row["week"]["capacityUsd"], 5.0);
                            assert_eq!(published["accounts"][1]["short"]["remainingUsd"], 0.0);
                            assert!(published["accounts"][1]["short"]["capacityUsd"].is_null());
                        }
                        4 => {
                            assert_eq!(data["current"], 1.25);
                            assert_eq!(data["exhausted"], 1);
                            assert!(data["demand"].is_null());
                            assert_eq!(pushes, ["quotaLow 0 $1.25"]);
                        }
                        31 => assert!(data.is_null()),
                        7 => {
                            assert_eq!(data["version"], 1);
                            assert_eq!(saved["settings"]["value"]["days"], 14);
                        }
                        11 => {
                            assert_eq!(data["snapshot"], published);
                            assert!(data["error"].is_string());
                        }
                        13 => {
                            assert_eq!(round, 3);
                            assert_eq!(data["snapshot"]["accounts"][0]["status"], "error");
                            assert_eq!(
                                data["snapshot"]["accounts"][0]["short"]["remainingUsd"],
                                1.25
                            );
                            assert!(data["error"].is_null());
                            published = data["snapshot"].clone();
                        }
                        19 => {
                            assert!(data["warning"].is_string());
                            assert_eq!(data["snapshot"]["accounts"][0]["status"], "normal");
                            assert_eq!(
                                data["snapshot"]["accounts"][0]["short"]["remainingUsd"],
                                1.2125
                            );
                            assert_eq!(data["snapshot"]["accounts"][0]["name"], "新账号名称");
                        }
                        17 | 23 => {
                            assert_eq!(data["snapshot"], published);
                            assert_eq!(data["settings"]["interval"], 0);
                        }
                        27 => assert!(data["snapshot"].is_null()),
                        29 => {
                            let row = &data["snapshot"]["accounts"][0];
                            assert_eq!(row["status"], "normal");
                            assert_eq!(row["short"]["remainingUsd"], 1.25);
                        }
                        _ => unreachable!(),
                    }
                    break;
                }
                other => panic!("未预期消息 {other:?}"),
            };
            write_frame(&mut host, &reply).await.unwrap();
        }
    }
    // 修改默认分组后没有匹配账号，旧余额不触发恢复；页面预览也不能产生推送
    assert_eq!(pushes, ["quotaLow 0 $1.25"]);
    assert!(saved["quota-alerts"]["value"]["current"]["amount"].is_null());
    task.abort();
}
