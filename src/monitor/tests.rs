//! 验证状态转换、监控范围、余额覆盖与通知请求编码
use super::*;
use crate::{
    forecast::summarize,
    notification::{
        Channel,
        template::{Templates, Variables},
        webhook::Webhook,
    },
};

fn account(id: &str, status: &str, reason: &str) -> Account {
    serde_json::from_value(json!({"id":id,"name":id,"enabled":status!="disabled","status":status,"errorReason":reason,"planType":"plus","groups":[]})).unwrap()
}

#[test]
fn restart_preserves_baseline_and_changes_in_reason_trigger_again() {
    let mut state = State::default();
    let settings = Settings::default();
    let mut check = |status: &str, reason: &str| {
        let accounts = [account("a", status, reason)];
        let (changes, _) = state.observe(&settings, &accounts, 1).unwrap();
        state = serde_json::from_value(json!(state)).unwrap();
        changes
    };
    assert!(check("error", "credential_expired").is_empty());
    assert!(check("error", "credential_expired").is_empty());
    assert_eq!(
        check("error", "account_banned")[0].reason,
        "上游账号已停用或封禁"
    );
    assert_eq!(check("disabled", "")[0].status, "已停用");
    assert!(check("normal", "")[0].recovered);
    assert_eq!(check("error", "credential_expired").len(), 1);
}

#[test]
fn token_refresh_only_alerts_after_two_consecutive_checks() {
    let mut state = State::default();
    let settings = Settings::default();
    let ok = [account("a", "normal", "")];
    let expired = [account("a", "error", "access_token_expired")];
    for accounts in [&ok, &expired, &ok, &expired] {
        assert!(state.observe(&settings, accounts, 1).unwrap().0.is_empty());
    }
    assert_eq!(state.observe(&settings, &expired, 2).unwrap().0.len(), 1);
    assert!(state.observe(&settings, &expired, 3).unwrap().0.is_empty());
    assert!(state.observe(&settings, &ok, 4).unwrap().0[0].recovered);
}

#[test]
fn first_batch_filters_scope_and_failed_directory_preserves_previous_state() {
    let mut state = State::default();
    let mut settings = Settings {
        initial: true,
        ..Settings::default()
    };
    settings.scope.ids = vec!["a".into(), "b".into()];
    let mut accounts = [
        account("a", "disabled", ""),
        account("b", "error", "account_unverified"),
        account("c", "normal", ""),
    ];
    let (changes, usable) = state.observe(&settings, &accounts, 1).unwrap();
    assert_eq!(state.report.total, 2);
    let vars = settings
        .templates
        .message(
            &changes,
            &Summary {
                time: 1,
                total: 2,
                available: usable.len(),
                balance: Default::default(),
            },
        )
        .unwrap();
    assert_eq!(vars["event"], "batch");
    assert!(vars["content"].contains("管理员已停用账号"));
    assert!(vars["content"].contains("身份验证"));
    accounts[0] = account("a", "normal", "");
    accounts[1] = account("b", "unknown", "");
    assert!(state.observe(&settings, &accounts, 2).is_err());
    assert_eq!(state.report.checked, 1);
    assert_eq!(state.statuses["a"], Status::Disabled);
}

#[test]
fn latest_health_and_observation_expiry_determine_balance_coverage() {
    let mut limited = account("model", "rate_limited", "");
    limited.quota = Some(
        serde_json::from_value(json!({"modelRateLimits":[{"model":"m"}],"pausedWindows":[]}))
            .unwrap(),
    );
    let accounts = [
        account("ok", "normal", ""),
        account("bad", "error", "credential_expired"),
        account("unknown", "normal", ""),
        limited,
    ];
    let (_, usable) = State::default()
        .observe(&Settings::default(), &accounts, 100)
        .unwrap();
    assert_eq!(usable.len(), 3);
    let view = json!({"now":90,"accounts":[
        {"id":"ok","planType":"plus","short":{"remainingUsd":30,"capacityUsd":40,"reset":200},"week":{"remainingUsd":50,"capacityUsd":100,"reset":300}},
        {"id":"bad","planType":"plus","week":{"remainingUsd":999,"capacityUsd":1000,"reset":300,"confirmed":true}},
        {"id":"model","planType":"plus","week":{"remainingUsd":20,"capacityUsd":100,"reset":300,"confirmed":true}}
    ]});
    let result = summarize(&view, &usable, 100);
    assert_eq!(result.estimated, 2);
    assert_eq!(result.current, Some(50.));
    assert_eq!(result.weekly, Some(70.));
    assert_eq!(summarize(&view, &usable, 200).current, Some(20.));
    assert_eq!(summarize(&view, &usable, 300).current, None);
    assert_eq!(summarize(&view, &[], 300).current, Some(0.));
}

#[test]
fn webhook_encodes_query_form_and_json_without_recursively_expanding_user_input() {
    let vars = Variables::from([
        ("title", "a&b".into()),
        ("content", "\"\n{{secret}}".into()),
    ]);
    let mut draft = json!({"method":"GET","url":"https://example.org/{{title}}","headers":{"X-Name":"{{title}}"},"query":{"q":"{{title}}"},"body":"{\"text\":\"{{content}}\"}","format":"json"});
    let build = |v: Value| serde_json::from_value::<Webhook>(v).unwrap().request(&vars);
    let (req, bytes) = build(draft.clone()).unwrap();
    assert_eq!(req.url, "https://example.org/a%26b?q=a%26b");
    assert_eq!(req.headers[0].1, b"a&b");
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["text"],
        vars["content"]
    );
    draft["method"] = json!("POST");
    draft["format"] = json!("form");
    assert_eq!(
        build(draft.clone()).unwrap().1,
        b"text=%22%0A%7B%7Bsecret%7D%7D"
    );
    draft["headers"]["X-Name"] = json!("{{content}}");
    assert!(build(draft).is_err());
}

#[test]
fn serverchan_derives_uid_and_limits_utf8_message() {
    let vars = Templates::default().sample("abnormal").unwrap();
    let config = Config::read(&json!({"sendKey":format!("scx-123-{}","x".repeat(24))})).unwrap();
    let mut long = vars.clone();
    long.insert("content", "测".repeat(12000));
    let (request, body) = config.secrets.request(Channel::ServerChan, &long).unwrap();
    assert_eq!(request.url, "https://123.max.ft07.com/v1/send");
    assert!(request.headers[0].1.starts_with(b"Bearer scx-123-"));
    let message: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(message["desp"].as_str().unwrap().len(), 32766);
    let invalid = Config::read(&json!({"sendKey":"scx-example.invalid-test"})).unwrap();
    assert!(invalid.secrets.request(Channel::ServerChan, &vars).is_err());
}
