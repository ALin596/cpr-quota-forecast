//! 上海时间需求训练与跨窗口余额模拟，覆盖预测页面和预警使用的共同指标
use super::*;
use serde_json::json;

// 上海周一零点，UTC 仍是周日
const NOW: i64 = 1797782400000;
fn account(id: &str, short: f64, week: f64, load: f64) -> Value {
    let window = |amount: f64, period: i64| {
        json!({
            "remainingUsd":amount,"capacityUsd":amount,"reset":NOW+period,"used":0,"confirmed":false
        })
    };
    let hours: Vec<_> = (1..=672)
        .map(|i| json!([NOW - i * HOUR, "m", 1000, load]))
        .collect();
    json!({"id":id,"groups":[],"planType":"plus","enabled":true,"status":"normal","hours":hours,
        "short":window(short,5*HOUR),"week":window(week,WEEK)})
}

fn forecast(rows: Value) -> Prediction {
    calculate(&json!({"now":NOW,"accounts":rows}), &Settings::default()).unwrap()
}

#[test]
fn weekly_weights_and_shanghai_weekend() {
    let mut history = demand::History::new(NOW);
    for n in 1..=4 {
        history.add(NOW - n * WEEK, None, Some((n * 10) as f64));
    }
    assert_eq!(history.train(NOW, 28).unwrap().predict(NOW), Some(20.));
    let mut history = demand::History::new(NOW);
    for day in 0..7 {
        history.add(
            NOW - (7 - day) * DAY,
            None,
            Some(if day < 5 { 10. } else { 80. }),
        );
    }
    let model = history.train(NOW, 7).unwrap();
    assert_eq!(model.predict(NOW), Some(10.));
    assert_eq!(model.predict(NOW + 5 * DAY), Some(80.));
}

#[test]
fn overflow_moves_to_another_account_and_backtest_holds_out_last_week() {
    let result = forecast(json!([account("a", 5., 1., 2.), account("b", 1., 5., 0.)]));
    assert_eq!(result.current, 2.);
    assert_eq!(result.points.len(), 168);
    assert_eq!(result.points[0].gap, 0.);
    assert_eq!(result.points[1].gap, 2.);
    assert_eq!(result.wape, Some(0.));
}

#[test]
fn mid_hour_reset_keeps_weekly_spend() {
    let mut a = account("a", 10., 20., 4.);
    a["short"]["reset"] = json!(NOW + HOUR / 2);
    a["short"]["remainingUsd"] = json!(1);
    let points = forecast(json!([a])).points;
    assert_eq!(points[0].gap, 1.);
    assert_eq!(points[0].available, 8.);
    assert_eq!(points[0].weekly, 17.);
    assert_eq!(points[167].weekly, 20.);
}

#[test]
fn supply_filters_do_not_shrink_demand_and_errors_exclude_stale_balances() {
    let a = account("a", 100., 200., 2.);
    let mut b = account("b", 50., 80., 3.);
    b["enabled"] = json!(false);
    b["groups"] = json!([{"id":"g","name":"测试"}]);
    let mut view = json!({"now":NOW,"accounts":[a,b]});
    for (status, groups, expected) in [
        ("enabled", vec![], 1),
        ("disabled", vec!["g"], 1),
        ("", vec![], 2),
        ("", vec![""], 1),
        ("enabled", vec!["g"], 0),
    ] {
        let settings=Settings::deserialize(&json!({"groups":groups,"ids":[],"plans":["plus"],"status":status,"model":"","days":28,"interval":5})).unwrap();
        let result = calculate(&view, &settings).unwrap();
        assert_eq!(result.demand, Some(840.));
        assert_eq!(result.count, expected);
    }
    view["accounts"][0]["status"] = json!("error");
    let result = calculate(&view, &Settings::default()).unwrap();
    assert_eq!(result.current, 0.);
    assert_eq!(result.week_count, 0);
    assert!(result.points.is_empty());
    assert_eq!(result.demand, Some(840.));
    view["accounts"][0]["status"] = json!("normal");
    assert_eq!(calculate(&view, &Settings::default()).unwrap().weekly, 200.);
}

#[test]
fn missing_expected_windows_and_confirmed_single_windows() {
    let mut a = account("a", 10., 100., 1.);
    a["short"] = Value::Null;
    assert_eq!(forecast(json!([a])).count, 0);
    a["week"]["confirmed"] = json!(true);
    a["week"]["remainingUsd"] = json!(60);
    a["week"]["reset"] = json!(NOW + HOUR);
    let single = forecast(json!([a]));
    assert_eq!(single.current, 60.);
    assert_eq!(single.points[0].available, 100.);
    assert_eq!(single.points[4].available, 96.);
    a["shortExpected"] = json!(true);
    let partial = forecast(json!([a]));
    assert_eq!(partial.count, 0);
    assert_eq!(partial.weekly, 60.);
    assert_eq!(partial.simulated_weekly_capacity, 0.);
    let mut short = account("a", 10., 100., 3.);
    short["week"] = Value::Null;
    short["short"]["confirmed"] = json!(true);
    let result = forecast(json!([short]));
    assert_eq!(result.weekly_capacity, 0.);
    assert_eq!(result.points[4].available, 10.);
    assert_eq!(result.points[4].gap, 3.);
}

#[test]
fn model_limits_tokens_and_demand_only() {
    let mut a = account("a", 10., 50., 0.);
    a["short"]["remainingUsd"] = json!(1);
    let hours: Vec<_> = (0..=672)
        .flat_map(|i| {
            [
                json!([NOW - i * HOUR, "低价", 500, 2]),
                json!([NOW - i * HOUR, "高价", 100, 4]),
            ]
        })
        .collect();
    a["hours"] = Value::Array(hours);
    for (model, hourly, tokens) in [("低价", 2., 500), ("高价", 4., 100), ("", 6., 600)] {
        let settings = Settings {
            model: model.into(),
            ..Settings::default()
        };
        let result = calculate(&json!({"now":NOW,"accounts":[a]}), &settings).unwrap();
        assert_eq!(result.current, 1.);
        assert_eq!(result.weekly, 50.);
        assert_eq!(result.demand, Some(hourly * 168.));
        assert_eq!(result.points[0].gap, hourly - 1.);
        assert_eq!(result.today_tokens, Some(tokens));
    }
}

#[test]
fn unknown_cost_is_distinct_from_zero_and_insufficient_history() {
    let mut a = account("a", 10., 100., 0.);
    assert_eq!(forecast(json!([a])).demand, Some(0.));
    a["hours"]
        .as_array_mut()
        .unwrap()
        .push(json!([NOW - WEEK, "m", 5000, null]));
    let partial = forecast(json!([a]));
    assert_eq!(partial.missing_hours, 1);
    assert!(partial.wape.is_none());
    a["hours"] = json!([[NOW, "m", 123, null], [NOW - HOUR, "m", 100, 2]]);
    let missing = forecast(json!([a]));
    assert!(missing.demand.is_none());
    assert_eq!(missing.today_tokens, Some(123));
    assert_eq!(missing.current, 10.);
    assert!(missing.points.is_empty());
}

#[test]
fn confirmed_zero_expires_and_does_not_imply_reset_capacity() {
    let mut a = account("a", 10., 100., 2.);
    a["week"] = json!({"used":100,"remainingUsd":0,"capacityUsd":null,"reset":NOW+WEEK});
    let known = forecast(json!([a]));
    assert_eq!(known.exhausted, 1);
    assert_eq!(known.week_count, 1);
    assert!(known.points.is_empty());
    a["week"]["reset"] = json!(NOW);
    let expired = forecast(json!([a]));
    assert_eq!(expired.exhausted, 0);
    assert_eq!(expired.week_count, 0);
}

#[test]
fn blended_buckets_count_one_history_account() {
    let mut a = account("a", 100., 150., 1.);
    a["short"]["source"] = json!("history");
    a["week"]["source"] = json!("blended");
    a["week"]["remainingUsd"] = json!(139.5);
    let b = account("b", 10., 15., 0.);
    let result = forecast(json!([a, b]));
    assert_eq!(result.history_count, 1);
    assert_eq!(result.current, 110.);
    assert_eq!(result.weekly, 154.5);
    assert_eq!(result.points[4].available, 110.);
    assert_eq!(result.points[4].weekly, 149.5);
    a["short"]["reset"] = json!(NOW);
    let expired = forecast(json!([a, b]));
    assert_eq!(expired.history_count, 0);
    assert_eq!(expired.weekly, 154.5);
}
