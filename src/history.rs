//! 汇总请求用量并从账号额度观测估算窗口容量。
use gateway_plugin_sdk::{
    PluginFault,
    call::{
        data::{QuotaDetails, QuotaHistoryQuery, QuotaHistorySample},
        services::usage::{
            ScanUsageRecords, UsageCost, UsageReadFilter, UsageReadItem, UsageRecordFilter,
        },
    },
    client::HostClient,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::Mutex;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
type AccountSeries = Arc<Mutex<HashMap<String, Series>>>;

#[derive(Default)]
pub struct Cache {
    records: HashMap<String, Vec<Record>>,
    next_start: i64,
    full_scan: i64,
    as_of: i64,
    pub plans: HashMap<String, Option<String>>,
    summaries: HashMap<String, Arc<History>>,
}

#[derive(PartialEq)]
struct Record {
    started: i64,
    completed: i64,
    model: String,
    usage: Usage,
}

#[derive(Clone, Copy, PartialEq)]
struct Usage {
    tokens: Option<u64>,
    usd: Option<f64>,
}

impl Usage {
    const ZERO: Self = Self {
        tokens: Some(0),
        usd: Some(0.),
    };

    // 任一请求缺少计量时，该维度整段未知，避免低估消耗。
    fn add(self, other: Self) -> Self {
        Self {
            tokens: self.tokens.zip(other.tokens).map(|(a, b)| a + b),
            usd: self.usd.zip(other.usd).map(|(a, b)| a + b),
        }
    }
}

impl Cache {
    pub async fn sync(
        &mut self,
        host: &HostClient,
        now: i64,
        rebuild: bool,
    ) -> Result<Value, PluginFault> {
        // 每天全量重建一次以跟随宿主清理和历史修订。平时覆盖最近一小时及在途请求所在区间。
        let full = rebuild || now - self.full_scan >= DAY;
        let start = if full { 0 } else { self.next_start };
        let mut reader = host
            .scan_usage_records(ScanUsageRecords {
                filter: UsageReadFilter {
                    records: UsageRecordFilter {
                        start_ms: start,
                        end_ms: now,
                        provider: Some("openai".into()),
                        model: None,
                        account_ref: None,
                        client_key_ref: None,
                    },
                    routing_group_ref: None,
                },
                batch_size: None,
            })
            .await?;
        let mut fresh = HashMap::<String, Vec<Record>>::new();
        let mut next = now - HOUR;
        while let Some(batch) = reader.next_batch().await? {
            for item in batch.items {
                let UsageReadItem::Record(row) = item else {
                    continue;
                };
                let data = row.data;
                let Some(completed) = data.completed_at_ms.filter(|t| *t < now) else {
                    next = next.min(data.started_at_ms);
                    continue;
                };
                if !row.usage_counted {
                    continue;
                }
                let Some(id) = data.account_ref else { continue };
                // 缓存、推理用量已经含在输入输出内，不能额外累加。
                let t = data.tokens;
                let tokens = t
                    .total_tokens
                    .map(|v| v.get())
                    .or_else(|| Some(t.input_tokens?.get() + t.output_tokens?.get()));
                // 沿用宿主费用快照，避免重复计算缓存和推理费用。
                let usd = match data.cost {
                    UsageCost::Known {
                        amount, currency, ..
                    } if currency.eq_ignore_ascii_case("USD") => amount
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.),
                    _ => None,
                };
                fresh.entry(id).or_default().push(Record {
                    started: data.started_at_ms,
                    completed,
                    model: data.model.unwrap_or_else(|| "未标明".into()),
                    usage: Usage { tokens, usd },
                });
            }
        }
        // 全部批次成功后一次替换，取消或读失败时保留上次完整结果。
        let mut changed = std::collections::HashSet::new();
        if full {
            self.records = fresh;
            self.summaries.clear();
            self.full_scan = now;
        } else {
            for (id, rows) in &mut self.records {
                let incoming = fresh.remove(id).unwrap_or_default();
                // 覆盖区间内的请求可能刚刚完成或被修订，只有实际差异才使该账号汇总失效。
                if rows
                    .iter()
                    .filter(|r| r.started >= start)
                    .eq(incoming.iter())
                {
                    continue;
                }
                rows.retain(|r| r.started < start);
                rows.extend(incoming);
                changed.insert(id.clone());
            }
            self.records.extend(fresh);
        }
        self.summaries.retain(|id, _| self.records.contains_key(id));
        self.next_start = next;
        self.as_of = now;
        let mut hours = HashMap::new();
        for id in self.records.keys() {
            if changed.contains(id) || !self.summaries.contains_key(id) {
                self.summaries
                    .insert(id.clone(), Arc::new(self.aggregate(id)));
            }
            hours.insert(id, self.summaries[id].hours_json());
        }
        let records = self.records.values().map(Vec::len).sum::<usize>();
        let first = self.records.values().flatten().map(|r| r.completed).min();
        Ok(json!({
            "now":now, "hours":hours, "fullScan":self.full_scan,
            "records":records, "start":first
        }))
    }

    pub fn invalidate(&mut self, id: &str) {
        self.summaries.remove(id);
    }

    pub fn account(&self, id: &str) -> (i64, Arc<History>) {
        (
            self.as_of,
            self.summaries.get(id).cloned().unwrap_or_default(),
        )
    }

    fn aggregate(&self, id: &str) -> History {
        let mut history = History {
            plan: self.plans.get(id).cloned().flatten(),
            observations: self
                .summaries
                .get(id)
                .map(|h| h.observations.clone())
                .unwrap_or_default(),
            ..History::default()
        };
        if let Some(rows) = self.records.get(id) {
            for row in rows {
                let hour = row.completed / HOUR * HOUR;
                let bucket = history
                    .hours
                    .entry((hour, row.model.clone()))
                    .or_insert(Usage::ZERO);
                *bucket = bucket.add(row.usage);
                history.events.push((row.completed, row.usage));
            }
            history.events.sort_unstable_by_key(|e| e.0);
        }
        history
    }
}

#[derive(Default)]
struct Series {
    end: i64,
    readings: Vec<QuotaHistorySample>,
}

#[derive(Default)]
pub struct History {
    plan: Option<String>,
    observations: AccountSeries,
    hours: BTreeMap<(i64, String), Usage>,
    events: Vec<(i64, Usage)>,
}

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Estimate {
    used: Option<f64>,
    reset: Option<i64>,
    used_usd: Option<f64>,
    remaining_usd: Option<f64>,
    capacity_usd: Option<f64>,
    sampled_percent: f64,
    low_sample: bool,
    cycle_cost: Coverage,
    sample_cost: Coverage,
    reason: Option<&'static str>,
    confirmed: bool,
}

impl History {
    fn hours_json(&self) -> Value {
        Value::Array(
            self.hours
                .iter()
                .map(|((hour, model), usage)| json!([hour, model, usage.tokens, usage.usd]))
                .collect(),
        )
    }

    pub async fn report(
        &self,
        host: &HostClient,
        quota: QuotaDetails,
        now: i64,
    ) -> Result<Value, PluginFault> {
        let mut report = json!({"schema":4,"observed":quota.observed_at_ms,"hours":self.hours_json(),"short":null,"week":null,"asOf":now});
        for w in quota.windows {
            // 专属模型桶与通用额度可能重叠，只汇总 Codex 账号级窗口。
            if !w
                .limit_id
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("codex"))
            {
                continue;
            }
            let (key, period) = match w.window_seconds {
                Some(18000) => ("short", 5 * HOUR),
                Some(604800) => ("week", 7 * DAY),
                _ => continue,
            };
            let mut result = Estimate {
                used: if w.limit_reached {
                    Some(100.)
                } else {
                    w.used_percent
                },
                reset: w.reset_at_ms,
                ..Estimate::default()
            };
            // 上游确认耗尽后，零余额独立于重置满额的估算。
            if result.used == Some(100.) && result.reset.is_some_and(|reset| reset > now) {
                result.remaining_usd = Some(0.);
            }
            if let (Some(reset), Some(observed), Some(used)) =
                (result.reset, quota.observed_at_ms, result.used)
            {
                let start = reset - period;
                if start <= observed
                    && observed <= now
                    && now < reset
                    && (0.0..=100.0).contains(&used)
                {
                    if self.events.is_empty() {
                        result.reason = Some(if used == 0. {
                            "等待新周期采样"
                        } else {
                            "本期暂无用量记录"
                        });
                    } else {
                        let mut cache = self.observations.lock().await;
                        let series = cache.entry(w.key.clone()).or_default();
                        match series
                            .load(host, &quota.account_id, &w.key, start, now)
                            .await
                        {
                            Ok(()) => {
                                self.estimate(&series.readings, start, observed, used, &mut result)
                            }
                            Err(e) => report["error"] = json!(e.message),
                        }
                    }
                }
            }
            report[key] = json!(result);
        }
        Ok(report)
    }

    // 当前快照决定预测终点，之后完成的请求不能配到较早的扣额读数上。
    fn estimate(
        &self,
        readings: &[QuotaHistorySample],
        start: i64,
        observed: i64,
        used: f64,
        result: &mut Estimate,
    ) {
        let mut anchors = Vec::new();
        let mut previous: Option<&QuotaHistorySample> = None;
        let mut high = 0.;
        let mut interrupted = false;
        let mut cycle_start = start;
        for sample in readings
            .iter()
            .filter(|s| (start..=observed).contains(&s.observed_at_ms))
        {
            if previous.is_some_and(|p| p.plan_type != sample.plan_type) {
                cycle_start = sample.observed_at_ms + 1;
                interrupted = true;
                anchors.clear();
                high = 0.;
            }
            previous = Some(sample);
            if sample.reset_at_ms.is_none_or(|r| r <= observed) {
                interrupted = true;
                anchors.clear();
                high = 0.;
                continue;
            }
            if sample.observed_at_ms == observed {
                break;
            }
            let percent = sample.used_percent;
            if percent < high {
                // 一个百分点以内的回落可能来自取整或并发，明显回落后只使用新基线。
                if high - percent <= 1. {
                    continue;
                }
                anchors.clear();
                interrupted = true;
            }
            high = percent;
            if anchors
                .last()
                .is_none_or(|&(_, prior)| percent - prior >= 5.)
            {
                anchors.push((sample.observed_at_ms, percent));
            }
        }
        // 目录套餐可能已更新而历史快照尚未跟上，旧套餐的扣额不能外推到新套餐。
        if let (Some(plan), Some(last)) = (&self.plan, previous.and_then(|p| p.plan_type.as_ref()))
            && !plan.eq_ignore_ascii_case(last)
        {
            result.reason = Some("套餐已变更，等待新观测");
            return;
        }
        let left = self.events.partition_point(|e| e.0 < cycle_start);
        let right = self.events.partition_point(|e| e.0 <= observed);
        if left >= right {
            result.reason = Some(if used == 0. {
                "等待新周期采样"
            } else {
                "本期暂无用量记录"
            });
            return;
        }
        let cycle = &self.events[left..right];
        (result.used_usd, result.cycle_cost) = summarize_cost(cycle);
        result.confirmed = !anchors.is_empty() || (!interrupted && left > 0);
        if high - used > 1. {
            result.reason = Some("额度回落，等待重新采样");
            return;
        }
        // 最近三个达到 5 个百分点的完整段加尾段，共用同一个分母。
        if anchors.last().is_some_and(|&(_, prior)| used - prior >= 5.) {
            anchors.push((observed, used));
        }
        let blocks = anchors.len().saturating_sub(1).min(3);
        let (progress, amount) = if blocks > 0 {
            let (base, percent) = anchors[anchors.len() - 1 - blocks];
            let first = cycle.partition_point(|e| e.0 <= base);
            let (amount, coverage) = summarize_cost(&cycle[first..]);
            result.sample_cost = coverage;
            (used - percent, amount)
        } else if !interrupted && left > 0 {
            // SDK 没有账号加入时间，仅周期前已有请求记录时允许从零累计。
            result.sample_cost = result.cycle_cost;
            (used, result.used_usd)
        } else {
            result.reason = Some(if result.used_usd.is_none() {
                "暂无可用美元费用"
            } else if !anchors.is_empty() || used < 5. {
                "采样进度不足 5 个百分点"
            } else {
                "等待配对观测"
            });
            return;
        };
        result.sampled_percent = progress;
        let Some(usd) = amount else {
            result.reason = Some(if result.sample_cost.total == 0 {
                "样本内暂无用量"
            } else {
                "样本内无美元费用"
            });
            return;
        };
        if progress < 5. {
            result.reason = Some("采样进度不足 5 个百分点");
            return;
        }
        result.low_sample = progress < 10. || blocks == 1;
        // 中途加入时，本周期已记金额加余额小于满额；重置需恢复完整的 100 个百分点。
        result.capacity_usd = Some(usd * 100. / progress);
        result.remaining_usd = Some(usd * (100. - used) / progress);
    }
}

#[derive(Default, Clone, Copy, serde::Serialize)]
struct Coverage {
    total: usize,
    missing: usize,
}

// 按同一批请求计算金额与覆盖率。明确记录的零美元也计入已知费用。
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

impl Series {
    async fn load(
        &mut self,
        host: &HostClient,
        id: &str,
        key: &str,
        start: i64,
        now: i64,
    ) -> Result<(), PluginFault> {
        if self.end >= now {
            return Ok(());
        }
        // 每次同步覆盖最近一小时，全部分页成功后再替换，避免中途失败丢失观测。
        let since = start.max(self.end - HOUR);
        let mut cursor = None;
        let mut samples = Vec::new();
        loop {
            let page = host
                .quota_history(QuotaHistoryQuery {
                    account_id: id.into(),
                    window_key: key.into(),
                    start_ms: since,
                    end_ms: now,
                    cursor,
                })
                .await?;
            samples.extend(page.samples);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        self.readings
            .retain(|r| (start..since).contains(&r.observed_at_ms));
        self.readings.extend(samples.into_iter().rev());
        self.end = now;
        Ok(())
    }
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
        let mut result = Estimate::default();
        data.estimate(&readings, 1, 6, 52., &mut result);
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
        let mut result = Estimate::default();
        data.estimate(&[], 1, 2, 50., &mut result);
        assert_eq!(result.capacity_usd, None);
        data.estimate(&[sample(1, 30.)], 1, 2, 50., &mut result);
        assert_eq!(result.remaining_usd, Some(50.));
        assert_eq!(result.capacity_usd, Some(100.));
        assert!(result.low_sample);
        let mut changed = sample(2, 50.);
        changed.plan_type = Some("pro".into());
        for readings in [vec![sample(1, 60.)], vec![sample(1, 30.), changed]] {
            let mut result = Estimate::default();
            data.estimate(&readings, 1, 2, 50., &mut result);
            assert_eq!(result.capacity_usd, None);
        }
    }
    #[test]
    fn expired_readings_and_previous_plans_cannot_seed_a_new_window() {
        let mut data = history(&[(0, Some(5.)), (2, Some(10.))]);
        let mut expired = sample(1, 10.);
        expired.reset_at_ms = Some(2);
        let mut result = Estimate::default();
        data.estimate(&[expired], 1, 2, 20., &mut result);
        assert_eq!(result.capacity_usd, None);
        data.plan = Some("pro".into());
        data.estimate(&[sample(1, 10.)], 1, 2, 20., &mut result);
        assert_eq!(result.capacity_usd, None);
    }

    #[test]
    fn cumulative_excludes_previous_cycle_and_distinguishes_zero_from_unknown() {
        for amount in [None, Some(0.), Some(10.)] {
            let data = history(&[(0, Some(100.)), (1, None), (2, amount)]);
            let mut result = Estimate::default();
            data.estimate(&[], 1, 2, 10., &mut result);
            assert_eq!(result.remaining_usd, amount.map(|v| v * 9.));
            assert_eq!(result.cycle_cost.total, 2);
            assert_eq!(
                result.sample_cost.missing,
                if amount.is_some() { 1 } else { 2 }
            );
        }
    }
}
