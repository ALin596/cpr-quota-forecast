use gateway_plugin_sdk::{
    PluginFault,
    call::{
        data::{QuotaDetails, QuotaHistoryQuery, QuotaHistorySample, QuotaWindowDetails},
        services::usage::{ScanUsageRecords, UsageReadFilter, UsageReadItem, UsageRecordFilter},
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
    tokens: Option<u64>,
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
                fresh.entry(id).or_default().push(Record {
                    started: data.started_at_ms,
                    completed,
                    model: data.model.unwrap_or_else(|| "未标明".into()),
                    tokens,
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
                    .or_insert(Some(0));
                *bucket = bucket.zip(row.tokens).map(|(a, b)| a + b);
                history.events.push((row.completed, row.tokens));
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
    observations: AccountSeries,
    hours: BTreeMap<(i64, String), Option<u64>>,
    events: Vec<(i64, Option<u64>)>,
}

impl History {
    fn hours_json(&self) -> Value {
        Value::Array(
            self.hours
                .iter()
                .map(|((hour, model), tokens)| json!([hour, model, tokens]))
                .collect(),
        )
    }

    pub async fn report(
        &self,
        host: &HostClient,
        quota: QuotaDetails,
        now: i64,
    ) -> Result<Value, PluginFault> {
        let mut report = json!({"observed":quota.observed_at_ms,"hours":self.hours_json(),"short":null,"week":null,"asOf":now});
        for w in quota.windows {
            // OpenAI 的通用窗口由 codex 标识，专属模型桶不能再加到账号总量中。
            if !w
                .limit_id
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("codex"))
            {
                continue;
            }
            let key = match w.window_seconds {
                Some(18000) => "short",
                Some(604800) => "week",
                _ => continue,
            };
            let (capacity, count, confirmed) =
                match self.capacity(host, &quota.account_id, &w, now).await {
                    Ok(value) => value,
                    Err(e) => {
                        report["error"] = json!(e.message);
                        (None, 0, false)
                    }
                };
            let used = if w.limit_reached {
                Some(100.0)
            } else {
                w.used_percent
            };
            report[key] = json!({"used":used,"reset":w.reset_at_ms,"capacity":capacity,"samples":count,"confirmed":confirmed});
        }
        Ok(report)
    }

    async fn capacity(
        &self,
        host: &HostClient,
        id: &str,
        w: &QuotaWindowDetails,
        now: i64,
    ) -> Result<(Option<f64>, usize, bool), PluginFault> {
        if self.events.is_empty() {
            return Ok((None, 0, false));
        }
        // 同一账号的重叠刷新串行合并，其他账号仍可并行。只在整页读取成功后提交缓存。
        let mut cache = self.observations.lock().await;
        let series = cache.entry(w.key.clone()).or_default();
        if series.end >= now {
            let end = series.readings.partition_point(|r| r.observed_at_ms < now);
            return Ok(self.measured(&series.readings[..end]));
        }
        let earliest = now - 28 * DAY;
        // 没有新的完成记录时沿用样本，过期样本按滚动范围淘汰。
        if series.end > 0
            && self
                .events
                .last()
                .is_some_and(|(time, _)| *time < series.end)
        {
            series.readings.retain(|s| s.observed_at_ms >= earliest);
            return Ok(self.measured(&series.readings));
        }
        let start = earliest.max(series.end - HOUR);
        let mut cursor = None;
        let mut samples = Vec::new();
        let mut threshold = 64;
        loop {
            let page = host
                .quota_history(QuotaHistoryQuery {
                    account_id: id.into(),
                    window_key: w.key.clone(),
                    start_ms: start,
                    end_ms: now,
                    cursor,
                })
                .await?;
            samples.extend(page.samples);
            cursor = page.next_cursor;
            // 冷启动从最近观测向前取样，六段覆盖至少 30 个百分点，低用量账号继续回溯到 28 天。
            if series.end == 0 && samples.len() >= threshold {
                threshold *= 2;
                samples.reverse();
                let enough = self.estimate(&samples).1 >= 6;
                samples.reverse();
                if enough {
                    break;
                }
            }
            if cursor.is_none() {
                break;
            }
        }
        series
            .readings
            .retain(|r| (earliest..start).contains(&r.observed_at_ms));
        series.readings.extend(samples.into_iter().rev());
        series.end = now;
        Ok(self.measured(&series.readings))
    }

    fn measured(&self, samples: &[QuotaHistorySample]) -> (Option<f64>, usize, bool) {
        let (capacity, count) = self.estimate(samples);
        (capacity, count, samples.len() >= 2)
    }

    fn estimate(&self, samples: &[QuotaHistorySample]) -> (Option<f64>, usize) {
        let Some(mut base) = samples.first() else {
            return (None, 0);
        };
        let mut values = Vec::new();
        for pair in samples.windows(2) {
            let (prev, current) = (&pair[0], &pair[1]);
            // 套餐更换后旧容量失效。周期切换或读数回落只切断当前差分区间。
            if current.plan_type != prev.plan_type {
                values.clear();
            }
            if current.plan_type != prev.plan_type
                // 允许同一周期内的秒级取整偏差，但不能跨过初始重置点。
                || !base.reset_at_ms.zip(current.reset_at_ms).is_some_and(|(a, b)| {
                    a.abs_diff(b) <= 60_000 && current.observed_at_ms < a.min(b)
                })
                || current.used_percent < prev.used_percent
            {
                base = current;
                continue;
            }
            let delta = current.used_percent - base.used_percent;
            if delta < 5.0 {
                continue;
            }
            let left = self.events.partition_point(|e| e.0 <= base.observed_at_ms);
            let right = self
                .events
                .partition_point(|e| e.0 <= current.observed_at_ms);
            let total: Option<u64> = self.events[left..right].iter().map(|e| e.1).sum();
            if let Some(tokens) = total.filter(|v| *v > 0) {
                values.push((tokens as f64 * 100.0 / delta, delta));
            }
            base = current;
        }
        // 按有效进度加权取中位数，减小上游百分比取整及异常区间的影响。
        values.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut remaining = values.iter().map(|v| v.1).sum::<f64>() / 2.0;
        for &(capacity, weight) in &values {
            remaining -= weight;
            if remaining <= 0.0 {
                return (Some(capacity), values.len());
            }
        }
        (None, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(time: i64, used: f64, reset: i64) -> QuotaHistorySample {
        QuotaHistorySample {
            observed_at_ms: time,
            used_percent: used,
            reset_at_ms: Some(reset),
            plan_type: Some("plus".into()),
        }
    }
    #[test]
    fn weekly_samples_allow_rounding_but_never_cross_reset() {
        let history = History {
            events: vec![(2000, Some(300)), (100_100, Some(600))],
            ..History::default()
        };
        let samples = [
            sample(1000, 0., 100_000),
            sample(2000, 10., 101_000),
            sample(100_100, 20., 100_000),
        ];
        assert_eq!(history.measured(&samples), (Some(3000.), 1, true));
    }
    #[test]
    fn capacity_uses_completed_tokens_and_separate_cycles() {
        let history = History {
            events: vec![(1, Some(900)), (2, Some(100)), (3, Some(200)), (5, None)],
            ..History::default()
        };
        let samples = [
            sample(1, 1., 10),
            sample(2, 3., 10),
            sample(3, 7., 10),
            sample(4, 15., 100020),
            sample(5, 25., 100020),
        ];
        assert_eq!(history.estimate(&samples), (Some(5000.), 1));
    }
}
