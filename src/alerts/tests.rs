//! 验证额度规则的边界、缺测、重启去重与旧配置升级
use super::*;
use crate::forecast::Point;

fn enabled() -> Rules {
    let mut rules = Rules::default();
    rules.current.enabled = true;
    rules.future.enabled = true;
    rules.recovery = true;
    rules.prepare(&Rules::default()).unwrap();
    rules
}

#[test]
fn each_rule_tracks_crossings_across_restarts_and_missing_samples() {
    let rules = enabled();
    let mut state = State::default();
    let mut prediction = Prediction::default();
    assert!(state.evaluate(&rules, &prediction).is_empty());
    prediction.count = 1;
    prediction.current = 299.;
    prediction.points = (1..=168).map(|_| Point::default()).collect();
    // 中间小时即便低于阈值，判断依据仍是第 6 个小时末
    prediction.points[5].available = 200.;
    let events = state.evaluate(&rules, &prediction);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].hours, 0);
    assert!(!events[0].recovered);
    state = serde_json::from_value(json!(state)).unwrap();
    assert!(state.evaluate(&rules, &Prediction::default()).is_empty());
    assert!(state.evaluate(&rules, &prediction).is_empty());
    prediction.points[5].available = 199.;
    let events = state.evaluate(&rules, &prediction);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].hours, 6);
    assert_eq!(events[0].amount, 199.);
    prediction.current = 300.;
    let events = state.evaluate(&rules, &prediction);
    assert_eq!(events.len(), 1);
    assert!(events[0].recovered);
    assert!(state.future.low);
    prediction.current = 1.;
    assert_eq!(state.evaluate(&rules, &prediction).len(), 1);
}

#[test]
fn silent_recovery_rearms_and_unknown_capacity_can_confirm_zero() {
    let mut rules = enabled();
    rules.recovery = false;
    let mut state = State::default();
    let mut prediction = Prediction::default();
    prediction.exhausted = 1;
    assert_eq!(state.evaluate(&rules, &prediction)[0].amount, 0.);
    prediction.current = 500.;
    assert!(state.evaluate(&rules, &prediction).is_empty());
    prediction.current = 20.;
    assert_eq!(state.evaluate(&rules, &prediction).len(), 1);
}

#[test]
fn validates_limits_and_resets_only_changed_rule() {
    let mut old = enabled();
    old.current.since = 1;
    old.future.since = 2;
    let mut rules = enabled();
    for hours in [0, 169] {
        rules.hours = hours;
        assert!(rules.prepare(&old).is_err());
    }
    rules.hours = 168;
    rules.prepare(&old).unwrap();
    assert_eq!(rules.current.since, 1);
    assert_ne!(rules.future.since, 2);
    rules.current.threshold = 0.;
    assert!(rules.prepare(&old).is_err());
}

#[test]
fn old_account_templates_remain_editable_and_quota_templates_have_defaults() {
    let mut data = json!(crate::settings::Settings::default());
    data.as_object_mut().unwrap().remove("alerts");
    let templates = data["templates"].as_object_mut().unwrap();
    templates.remove("quotaLow");
    templates.remove("quotaRecovery");
    templates.get_mut("abnormal").unwrap()["title"] = json!("我的旧模板");
    let config = Config::read(&json!({"monitor":data})).unwrap();
    assert!(!config.settings.alerts.enabled());
    let templates = config.settings.templates;
    assert_eq!(templates.sample("abnormal").unwrap()["title"], "我的旧模板");
    let vars = templates.sample("quotaLow").unwrap();
    assert_eq!(vars["thresholdUsd"], "$200.00");
    assert!(vars["content"].contains("$162.30"));
    assert!(templates.sample("quotaRecovery").unwrap()["title"].contains("恢复"));
}
