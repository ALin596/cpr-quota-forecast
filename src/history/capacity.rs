//! 短窗和周窗独立采样，以同套餐的可靠满额校准新周期
use super::{DAY, HOUR, History, Usage};
use gateway_plugin_sdk::{
    PluginFault,
    call::data::{QuotaDetails, QuotaHistorySample},
    client::HostClient,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MIN_PROGRESS: f64 = 5.;
const FULL_PROGRESS: f64 = 10.;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct AccountMemory {
    plan: Option<String>,
    short: Option<WindowMemory>,
    week: Option<WindowMemory>,
}

impl AccountMemory {
    pub fn for_plan(previous: Option<&Self>, plan: Option<&str>) -> Self {
        let plan = plan.map(str::to_ascii_lowercase);
        match previous {
            Some(old) if old.plan == plan => old.clone(),
            _ => Self {
                plan,
                ..Self::default()
            },
        }
    }
}

// 曾见过的窗口即使暂时缺失也要保留，防止双窗账号被当作单窗模拟
#[derive(Clone, Default, Serialize, Deserialize)]
struct WindowMemory {
    baseline: Option<Capacity>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Capacity {
    usd: f64,
    reset: i64,
    observed: i64,
    progress: f64,
}

#[derive(Clone, Copy)]
struct Cycle {
    start: i64,
    reset: i64,
    observed: i64,
    used: f64,
}

#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Source {
    History,
    Blended,
    Current,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Estimate {
    used: Option<f64>,
    reset: Option<i64>,
    used_usd: Option<f64>,
    remaining_usd: Option<f64>,
    capacity_usd: Option<f64>,
    sampled_percent: f64,
    low_sample: bool,
    source: Option<Source>,
    cycle_cost: Coverage,
    sample_cost: Coverage,
    reason: Option<&'static str>,
    confirmed: bool,
}

enum Sample {
    Interrupted,
    Pending,
    Measured(f64),
}

fn same_plan(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => a == b,
    }
}

// 额度观测只负责划分连续的消耗段，费用在确定时间范围后统一汇总
struct Segments {
    cycle_start: i64,
    interrupted: bool,
    reversed: bool,
    anchors: Vec<(i64, f64)>,
}

impl Cycle {
    fn segments(
        &self,
        readings: &[QuotaHistorySample],
        plan: Option<&str>,
    ) -> Result<Segments, &'static str> {
        let mut anchors = Vec::new();
        let mut previous: Option<&QuotaHistorySample> = None;
        let mut high = 0.;
        let mut interrupted = false;
        let mut cycle_start = self.start;
        for sample in readings
            .iter()
            .filter(|s| (self.start..=self.observed).contains(&s.observed_at_ms))
        {
            if previous
                .is_some_and(|p| !same_plan(p.plan_type.as_deref(), sample.plan_type.as_deref()))
            {
                cycle_start = sample.observed_at_ms + 1;
                interrupted = true;
                anchors.clear();
                high = 0.;
            }
            previous = Some(sample);
            if sample.reset_at_ms.is_none_or(|r| r <= self.observed) {
                interrupted = true;
                anchors.clear();
                high = 0.;
                continue;
            }
            if sample.observed_at_ms == self.observed {
                break;
            }
            let percent = sample.used_percent;
            if percent < high {
                // 一个百分点以内的回落可能来自取整或并发，明显回落后只使用新基线
                if high - percent <= 1. {
                    continue;
                }
                anchors.clear();
                interrupted = true;
            }
            high = percent;
            if anchors
                .last()
                .is_none_or(|&(_, prior)| percent - prior >= MIN_PROGRESS)
            {
                anchors.push((sample.observed_at_ms, percent));
            }
        }
        // 目录套餐可能已更新而历史快照尚未跟上，旧套餐的扣额不能外推到新套餐
        if let (Some(plan), Some(last)) = (plan, previous.and_then(|p| p.plan_type.as_ref()))
            && !plan.eq_ignore_ascii_case(last)
        {
            return Err("套餐已变更，等待新观测");
        }
        if anchors
            .last()
            .is_some_and(|&(_, prior)| self.used - prior >= MIN_PROGRESS)
        {
            anchors.push((self.observed, self.used));
        }
        Ok(Segments {
            cycle_start,
            interrupted,
            reversed: high - self.used > 1.,
            anchors,
        })
    }
}

impl History {
    pub async fn report(
        &self,
        host: &HostClient,
        quota: &QuotaDetails,
        now: i64,
        memory: &mut AccountMemory,
    ) -> Result<Value, PluginFault> {
        let mut report = json!({
            "observed": quota.observed_at_ms,
            "hours": self.hours_json(),
            "short": null,
            "week": null,
        });
        for w in &quota.windows {
            // 专属模型桶与通用额度可能重叠，只汇总 Codex 账号级窗口
            if !w
                .limit_id
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("codex"))
            {
                continue;
            }
            let (key, period, slot) = match w.window_seconds {
                Some(18000) => ("short", 5 * HOUR, &mut memory.short),
                Some(604800) => ("week", 7 * DAY, &mut memory.week),
                _ => continue,
            };
            let window = slot.get_or_insert_default();
            let used = if w.limit_reached {
                Some(100.)
            } else {
                w.used_percent
            };
            let mut result = Estimate {
                used,
                reset: w.reset_at_ms,
                ..Estimate::default()
            };
            // 上游确认耗尽后，零余额独立于重置满额的估算
            if used == Some(100.) && result.reset.is_some_and(|reset| reset > now) {
                result.remaining_usd = Some(0.);
            }
            if let (Some(reset), Some(observed), Some(used)) =
                (result.reset, quota.observed_at_ms, used)
                && (reset - period..=now).contains(&observed)
                && now < reset
                && (0.0..=100.0).contains(&used)
            {
                let cycle = Cycle {
                    start: reset - period,
                    reset,
                    observed,
                    used,
                };
                let mut cache = self.observations.lock().await;
                let series = cache.entry(w.key.clone()).or_default();
                // 首次同步从上一个周期恢复容量，已有可靠基准时仅维护本期观测
                let since = if window.baseline.is_none() {
                    cycle.start - period
                } else {
                    cycle.start
                };
                if !self.events.is_empty() && since < now {
                    series
                        .load(host, &quota.account_id, &w.key, since, now)
                        .await?;
                }
                self.calibrate(
                    &series.readings,
                    cycle,
                    memory.plan.as_deref(),
                    window,
                    &mut result,
                );
            }
            report[key] = json!(result);
        }
        report["shortExpected"] = json!(memory.short.is_some());
        report["weekExpected"] = json!(memory.week.is_some());
        Ok(report)
    }

    fn calibrate(
        &self,
        readings: &[QuotaHistorySample],
        cycle: Cycle,
        plan: Option<&str>,
        memory: &mut WindowMemory,
        result: &mut Estimate,
    ) {
        let sample = self.measure(readings, cycle, plan, result);
        if matches!(sample, Sample::Interrupted) {
            return;
        }
        // 只有完整的本期费用和足够的扣额进度才能更新基准，混合结果永远不参与下一轮校准
        if let Sample::Measured(usd) = sample
            && result.reliable()
        {
            if memory
                .baseline
                .is_none_or(|old| old.observed <= cycle.observed)
            {
                memory.baseline = Some(Capacity::new(usd, cycle, result.sampled_percent));
            }
            result.apply(usd, cycle.used, Source::Current);
            return;
        }
        if memory.baseline.is_none() {
            memory.baseline = self.previous_capacity(readings, cycle, plan);
        }
        // 本期缺费时保留上一次完整估算，禁止把本期估算再混回同一周期的样本
        let previous = memory.baseline.filter(|old| {
            (old.observed < cycle.start && old.reset < cycle.reset)
                || (old.reset == cycle.reset
                    && old.observed <= cycle.observed
                    && result.sample_cost.missing > 0)
        });
        match (previous, sample) {
            (Some(old), Sample::Measured(usd))
                if result.sample_cost.missing == 0 && result.sampled_percent > MIN_PROGRESS =>
            {
                let weight =
                    (result.sampled_percent - MIN_PROGRESS) / (FULL_PROGRESS - MIN_PROGRESS);
                result.apply(
                    old.usd + (usd - old.usd) * weight,
                    cycle.used,
                    Source::Blended,
                );
            }
            (Some(old), _) => result.apply(old.usd, cycle.used, Source::History),
            (None, Sample::Measured(usd)) => result.apply(usd, cycle.used, Source::Current),
            (None, _) => {}
        }
    }

    // 以旧周期最后一次真实观测为终点，费用、比例和采样锚点都限制在那个周期内
    fn previous_capacity(
        &self,
        readings: &[QuotaHistorySample],
        cycle: Cycle,
        plan: Option<&str>,
    ) -> Option<Capacity> {
        let end = readings.partition_point(|s| s.observed_at_ms < cycle.start);
        let last = readings[..end].last()?;
        let reset = last.reset_at_ms?;
        let start = reset - (cycle.reset - cycle.start);
        // 提前重置时旧窗口的预定到期时间仍在未来，按观测归属和重置顺序区分两期。
        if !same_plan(plan, last.plan_type.as_deref())
            || reset >= cycle.reset
            || !(start..reset).contains(&last.observed_at_ms)
            || !(0.0..=100.0).contains(&last.used_percent)
        {
            return None;
        }
        let prior = Cycle {
            start,
            reset,
            observed: last.observed_at_ms,
            used: last.used_percent,
        };
        let mut result = Estimate::default();
        let Sample::Measured(usd) = self.measure(&readings[..end], prior, plan, &mut result) else {
            return None;
        };
        result
            .reliable()
            .then(|| Capacity::new(usd, prior, result.sampled_percent))
    }

    // 周窗汇总本期完整段，避免最后几笔高价请求主导下周满额。短窗只取最近三个完整段。
    fn complete_sample(
        &self,
        anchors: &[(i64, f64)],
        cycle: Cycle,
    ) -> Option<(f64, f64, Coverage)> {
        let &(last, _) = anchors.last()?;
        let weekly = cycle.reset - cycle.start == 7 * DAY;
        let mut progress = 0.;
        let mut usd = 0.;
        let mut total = 0;
        let mut blocks = 0;
        for pair in anchors.windows(2).rev() {
            let (base, percent) = pair[0];
            let (end, used) = pair[1];
            let (amount, coverage) = self.sample_cost(base, percent, end);
            // 缺费时连同该段对应的消耗比例一起剔除，保留其他独立区间。
            let Some(amount) = amount.filter(|_| coverage.missing == 0) else {
                continue;
            };
            usd += amount;
            total += coverage.total;
            progress += used - percent;
            // 尾段只跟随最后一个有效配对，避免把缺费段之后的费用计入更早的样本。
            if end == last && last < cycle.observed && cycle.used >= used {
                let (tail, coverage) = self.sample_cost(last, used, cycle.observed);
                if let Some(amount) = tail
                    && coverage.missing == 0
                {
                    usd += amount;
                    total += coverage.total;
                    progress += cycle.used - used;
                }
            }
            blocks += 1;
            if blocks == 3 && !weekly {
                break;
            }
        }
        (progress >= FULL_PROGRESS).then_some((progress, usd, Coverage { total, missing: 0 }))
    }

    fn sample_cost(&self, base: i64, percent: f64, observed: i64) -> (Option<f64>, Coverage) {
        // 首笔请求返回的额度可能仍为 0% 已用，其费用已计入随后的扣额，须保留这笔开销。
        let first = self
            .events
            .partition_point(|e| e.0 < base || (e.0 == base && percent > 0.));
        let end = self.events.partition_point(|e| e.0 <= observed);
        summarize_cost(&self.events[first..end])
    }

    // 当前快照决定预测终点，之后完成的请求不能配到较早的扣额读数上
    fn measure(
        &self,
        readings: &[QuotaHistorySample],
        cycle: Cycle,
        plan: Option<&str>,
        result: &mut Estimate,
    ) -> Sample {
        let Segments {
            cycle_start,
            interrupted,
            reversed,
            anchors,
        } = match cycle.segments(readings, plan) {
            Ok(segments) => segments,
            Err(reason) => {
                result.reason = Some(reason);
                return Sample::Interrupted;
            }
        };
        let Cycle { observed, used, .. } = cycle;
        let pending = if interrupted {
            Sample::Interrupted
        } else {
            Sample::Pending
        };
        let left = self.events.partition_point(|e| e.0 < cycle_start);
        let right = self.events.partition_point(|e| e.0 <= observed);
        // 回落会使扣额进度失效，已记录的请求费用仍属于本期
        if left < right {
            (result.used_usd, result.cycle_cost) = summarize_cost(&self.events[left..right]);
            result.confirmed = !anchors.is_empty() || (!interrupted && left > 0);
        }
        if reversed {
            result.reason = Some("额度回落，等待重新采样");
            return Sample::Interrupted;
        }
        if left >= right {
            result.reason = Some(if used == 0. {
                "等待新周期采样"
            } else {
                "本期暂无用量记录"
            });
            return pending;
        }
        let blocks = anchors.len().saturating_sub(1).min(3);
        let (progress, amount) =
            if let Some((progress, usd, coverage)) = self.complete_sample(&anchors, cycle) {
                result.sample_cost = coverage;
                (progress, Some(usd))
            } else if blocks > 0 {
                // 可靠样本不足时保留原始区间的覆盖率，缺费估值只用于展示。
                let (base, percent) = anchors[anchors.len() - 1 - blocks];
                let (amount, coverage) = self.sample_cost(base, percent, observed);
                result.sample_cost = coverage;
                (used - percent, amount)
            } else if !interrupted && left > 0 {
                // SDK 没有账号加入时间，仅周期前已有请求记录时允许从零累计
                result.sample_cost = result.cycle_cost;
                (used, result.used_usd)
            } else {
                result.reason = Some(if result.used_usd.is_none() {
                    "暂无可用美元费用"
                } else if !anchors.is_empty() || used < MIN_PROGRESS {
                    "采样进度不足 5 个百分点"
                } else {
                    "等待配对观测"
                });
                return pending;
            };
        result.sampled_percent = progress;
        let Some(usd) = amount else {
            result.reason = Some(if result.sample_cost.total == 0 {
                "样本内暂无用量"
            } else {
                "样本内无美元费用"
            });
            return pending;
        };
        if progress < MIN_PROGRESS {
            result.reason = Some("采样进度不足 5 个百分点");
            return pending;
        }
        result.low_sample = progress < FULL_PROGRESS || blocks == 1;
        Sample::Measured(usd * 100. / progress)
    }
}

impl Estimate {
    fn reliable(&self) -> bool {
        self.sampled_percent >= FULL_PROGRESS && self.sample_cost.missing == 0
    }

    fn apply(&mut self, capacity: f64, used: f64, source: Source) {
        self.capacity_usd = Some(capacity);
        self.remaining_usd = Some(capacity * (100. - used) / 100.);
        self.confirmed = true;
        self.reason = None;
        self.low_sample &= source == Source::Current;
        self.source = Some(source);
    }
}

impl Capacity {
    fn new(usd: f64, cycle: Cycle, progress: f64) -> Self {
        Self {
            usd,
            observed: cycle.observed,
            reset: cycle.reset,
            progress,
        }
    }
}

#[derive(Default, Clone, Copy, Serialize)]
struct Coverage {
    total: usize,
    missing: usize,
}

// 按同一批请求计算金额与覆盖率。明确记录的零美元也计入已知费用
fn summarize_cost(events: &[(i64, Usage)]) -> (Option<f64>, Coverage) {
    let mut missing = 0;
    let mut total_usd = 0.;
    for (_, usage) in events {
        match usage.usd {
            Some(amount) => total_usd += amount,
            None => missing += 1,
        }
    }
    let total = events.len();
    (
        (missing < total).then_some(total_usd),
        Coverage { total, missing },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(time: i64, used: f64) -> QuotaHistorySample {
        QuotaHistorySample {
            observed_at_ms: time,
            used_percent: used,
            plan_type: Some("plus".into()),
            reset_at_ms: Some(100),
        }
    }
    fn history(costs: &[(i64, Option<f64>)]) -> History {
        History {
            events: costs
                .iter()
                .map(|&(t, usd)| (t, Usage { tokens: None, usd }))
                .collect(),
            ..History::default()
        }
    }
    fn estimate(
        data: &History,
        readings: &[QuotaHistorySample],
        observed: i64,
        used: f64,
        plan: &str,
    ) -> Estimate {
        let mut result = Estimate::default();
        let cycle = Cycle {
            start: 1,
            reset: 100,
            observed,
            used,
        };
        data.calibrate(
            readings,
            cycle,
            Some(plan),
            &mut WindowMemory::default(),
            &mut result,
        );
        result
    }

    #[test]
    fn recent_three_blocks_include_tail_and_exclude_later_requests() {
        let data = history(&[
            (1, None),
            (2, Some(50.)),
            (3, Some(5.)),
            (4, Some(5.)),
            (5, Some(5.)),
            (6, Some(2.)),
            (7, Some(50.)),
        ]);
        let readings = [
            sample(1, 30.),
            sample(2, 35.),
            sample(3, 40.),
            sample(4, 45.),
            sample(5, 50.),
        ];
        let result = estimate(&data, &readings, 6, 52., "plus");
        assert_eq!(result.cycle_cost.missing, 1);
        assert_eq!(result.sample_cost.missing, 0);
        assert_eq!(result.sample_cost.total, 4);
        assert_eq!(result.used_usd, Some(67.));
        assert_eq!(result.sampled_percent, 17.);
        assert_eq!(result.remaining_usd, Some(48.));
        assert_eq!(result.capacity_usd, Some(100.));
        assert!(!result.low_sample);
    }
    #[test]
    fn mid_cycle_needs_a_pair_and_never_crosses_a_reversal_or_plan_change() {
        let data = history(&[(2, Some(20.))]);
        let result = estimate(&data, &[], 2, 50., "plus");
        assert_eq!(result.capacity_usd, None);
        let result = estimate(&data, &[sample(1, 30.)], 2, 50., "plus");
        assert_eq!(result.remaining_usd, Some(50.));
        assert_eq!(result.capacity_usd, Some(100.));
        assert!(result.low_sample);
        let mut changed = sample(2, 50.);
        changed.plan_type = Some("pro".into());
        for readings in [vec![sample(1, 60.)], vec![sample(1, 30.), changed]] {
            let result = estimate(&data, &readings, 2, 50., "plus");
            assert_eq!(result.capacity_usd, None);
        }
    }
    #[test]
    fn expired_readings_and_previous_plans_cannot_seed_a_new_window() {
        let data = history(&[(0, Some(5.)), (2, Some(10.))]);
        let mut expired = sample(1, 10.);
        expired.reset_at_ms = Some(2);
        let result = estimate(&data, &[expired], 2, 20., "plus");
        assert_eq!(result.capacity_usd, None);
        let result = estimate(&data, &[sample(1, 10.)], 2, 20., "pro");
        assert_eq!(result.capacity_usd, None);
    }

    #[test]
    fn cumulative_excludes_previous_cycle_and_distinguishes_zero_from_unknown() {
        for amount in [None, Some(0.), Some(10.)] {
            let data = history(&[(0, Some(100.)), (1, None), (2, amount)]);
            let result = estimate(&data, &[], 2, 10., "plus");
            assert_eq!(result.remaining_usd, amount.map(|v| v * 9.));
            assert_eq!(result.cycle_cost.total, 2);
            assert_eq!(
                result.sample_cost.missing,
                if amount.is_some() { 1 } else { 2 }
            );
        }
    }

    #[test]
    fn reset_inherits_capacity_then_weights_only_independent_samples() {
        let data = history(&[
            (60, Some(20.)),
            (103, Some(3.6)),
            (105, Some(2.4)),
            (107, Some(2.4)),
            (110, Some(3.6)),
        ]);
        let mut memory = WindowMemory::default();
        let mut measure = |start, observed, used, readings: &[QuotaHistorySample]| {
            let mut result = Estimate::default();
            let cycle = Cycle {
                start,
                reset: start + 100,
                observed,
                used,
            };
            data.calibrate(readings, cycle, Some("plus"), &mut memory, &mut result);
            result
        };
        let last = measure(0, 60, 95., &[sample(10, 75.)]);
        assert_eq!(last.remaining_usd, Some(5.));
        for (time, used, capacity, balance, source) in [
            (100, 0., 100., 100., Source::History),
            (103, 3., 100., 97., Source::History),
            (105, 5., 100., 95., Source::History),
            (107, 7., 108., 100.44, Source::Blended),
            (107, 7., 108., 100.44, Source::Blended),
            (110, 10., 120., 108., Source::Current),
            (200, 0., 120., 120., Source::History),
            (300, 100., 120., 0., Source::History),
        ] {
            let result = measure(time / 100 * 100, time, used, &[]);
            assert_eq!(result.source, Some(source));
            assert!((result.capacity_usd.unwrap() - capacity).abs() < 1e-9);
            assert!((result.remaining_usd.unwrap() - balance).abs() < 1e-9);
            assert!(result.confirmed && result.reason.is_none());
        }
    }

    #[test]
    fn early_reset_uses_the_previous_cycle_on_cold_start_and_from_memory() {
        let data = history(&[(30, Some(20.)), (55, Some(3.)), (60, Some(4.))]);
        let readings = [sample(10, 75.), sample(30, 95.)];
        let mut memory = WindowMemory::default();
        // 旧窗口原定 100 到期，实际在 50 重置，新一轮观测仍然早于 100。
        for (observed, used, expected) in [(55, 3., 97.), (60, 7., 93.)] {
            let mut result = Estimate::default();
            let cycle = Cycle {
                start: 50,
                reset: 150,
                observed,
                used,
            };
            let available = if observed == 55 { &readings[..] } else { &[] };
            data.calibrate(available, cycle, Some("plus"), &mut memory, &mut result);
            assert_eq!(result.remaining_usd, Some(expected));
            assert_eq!(result.used_usd, Some(used));
            assert_eq!(
                result.source,
                Some(if used == 3. {
                    Source::History
                } else {
                    Source::Blended
                })
            );
        }
    }

    #[test]
    fn zero_percent_reading_includes_the_first_request_once() {
        let data = history(&[(1, Some(1.5)), (2, Some(1.28)), (3, Some(0.14))]);
        let result = estimate(&data, &[sample(1, 0.), sample(2, 9.)], 3, 17., "plus");
        assert_eq!(result.sample_cost.total, 3);
        assert!((result.capacity_usd.unwrap() - 292. / 17.).abs() < 1e-9);
    }

    #[test]
    fn weekly_baseline_excludes_both_cost_and_progress_of_incomplete_segments() {
        let data = history(&[
            (2, Some(5.)),
            (3, Some(5.)),
            (4, None),
            (5, Some(5.)),
            (6, Some(9.)),
            (7, None),
            (8, Some(50.)),
        ]);
        let readings = (1..=7)
            .map(|i| sample(i, 5. * i as f64))
            .chain([sample(8, 35.)])
            .collect::<Vec<_>>();
        let cycle = Cycle {
            start: 50,
            reset: 50 + 7 * DAY,
            observed: 51,
            used: 0.,
        };
        let baseline = data
            .previous_capacity(&readings, cycle, Some("plus"))
            .unwrap();
        assert_eq!(baseline.progress, 20.);
        assert_eq!(baseline.usd, 120.);
        assert!(
            data.previous_capacity(&readings, cycle, Some("team"))
                .is_none()
        );
    }

    #[test]
    fn missing_costs_do_not_replace_the_last_complete_capacity() {
        let data = history(&[(60, Some(20.)), (101, None), (102, Some(1.))]);
        let mut memory = WindowMemory::default();
        let readings = [sample(10, 75.), sample(60, 95.)];
        for (observed, used) in [(101, 7.), (102, 15.)] {
            let mut result = Estimate::default();
            let cycle = Cycle {
                start: 100,
                reset: 200,
                observed,
                used,
            };
            data.calibrate(&readings, cycle, Some("plus"), &mut memory, &mut result);
            assert_eq!(result.sample_cost.missing, 1);
            assert_eq!(result.source, Some(Source::History));
            assert_eq!(result.capacity_usd, Some(100.));
            assert_eq!(result.remaining_usd, Some(100. - used));
        }
    }

    #[test]
    fn cold_start_excludes_other_plans_and_incomplete_previous_cycles() {
        let data = history(&[(60, Some(20.))]);
        let next = Cycle {
            start: 100,
            reset: 200,
            observed: 100,
            used: 0.,
        };
        let mut account = AccountMemory::for_plan(None, Some("Plus"));
        let memory = account.short.get_or_insert_default();
        for (plan, last) in [("pro", 95.), ("plus", 82.), ("plus", 95.)] {
            let mut result = Estimate::default();
            data.calibrate(
                &[sample(10, 75.), sample(60, last)],
                next,
                Some(plan),
                memory,
                &mut result,
            );
            assert_eq!(
                result.capacity_usd,
                (plan == "plus" && last == 95.).then_some(100.)
            );
        }
        let same = AccountMemory::for_plan(Some(&account), Some("PLUS"));
        assert!(same.short.unwrap().baseline.is_some());
        let changed = AccountMemory::for_plan(Some(&account), Some("pro"));
        assert!(changed.short.is_none());
    }

    #[test]
    fn incomplete_tail_keeps_the_last_reliable_measurement_in_this_cycle() {
        let data = history(&[
            (1, Some(1.)),
            (110, Some(10.)),
            (115, None),
            (120, Some(14.)),
        ]);
        let mut memory = WindowMemory::default();
        for (observed, used, expected, source) in [
            (110, 10., 100., Source::Current),
            (115, 15., 100., Source::History),
            (120, 20., 100., Source::History),
        ] {
            let cycle = Cycle {
                start: 100,
                reset: 200,
                observed,
                used,
            };
            let mut result = Estimate::default();
            data.calibrate(&[], cycle, Some("plus"), &mut memory, &mut result);
            assert_eq!(result.source, Some(source));
            assert_eq!(result.capacity_usd, Some(expected));
        }
    }
}
