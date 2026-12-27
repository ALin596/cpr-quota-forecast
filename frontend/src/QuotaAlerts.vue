<script setup lang="ts">
import { computed } from 'vue'
import { money, stamp } from './format'
import type { AlertReport, AlertRules } from './api/modules/monitor'
import type { Settings } from './api/modules/quota'

const props = defineProps<{ defaults: Settings; report?: AlertReport | null }>()
const rules = defineModel<AlertRules>({ required: true })
// 预警使用保存的默认范围，额外标明停用账号参与模拟，避免与实时账号监控口径混淆
const scope = computed(() => {
  const { groups, plans, ids, status, model, days } = props.defaults
  return [
    status === 'enabled' ? '已启用账号' : status === 'disabled' ? '模拟启用已停用账号' : '全部账号（含停用模拟）',
    groups.length && groups.length + ' 个分组',
    plans.join('、'),
    ids.length && ids.length + ' 个指定账号',
    model || '全部模型',
    days ? '近 ' + days + ' 天' : '全部历史',
  ].filter(Boolean).join(' · ')
})
const invalidHours = computed(() => !Number.isInteger(rules.value.hours) || rules.value.hours < 1 || rules.value.hours > 168)
</script>

<template>
  <section class="panel">
    <div class="heading"><h2>额度预警</h2><small>等价美元 USD</small></div>
    <div class="rule">
      <label><input v-model="rules.current.enabled" type="checkbox" /> 当前可用额度</label>
      <label>低于 <input v-model.number="rules.current.threshold" type="number" min="0.01" step="0.01" aria-label="当前额度阈值" /> 美元</label>
    </div>
    <div class="rule">
      <label><input v-model="rules.future.enabled" type="checkbox" /> 未来预计额度</label>
      <label><input v-model.number="rules.hours" type="number" min="1" max="168" step="1" aria-label="预测小时数" /> 小时后</label>
      <label>低于 <input v-model.number="rules.future.threshold" type="number" min="0.01" step="0.01" aria-label="未来额度阈值" /> 美元</label>
    </div>
    <small v-if="invalidHours" class="risk">请输入 1 至 168 的整数小时</small>
    <small v-if="!(rules.current.threshold > 0 && rules.future.threshold > 0)" class="risk">预警金额必须大于零</small>
    <div class="foot">
      <label><input v-model="rules.recovery" type="checkbox" /> 额度恢复至阈值或以上时通知</label>
      <span>每条规则首次低于阈值时提醒一次，恢复后可再次触发</span>
    </div>
  </section>
  <section class="panel">
    <div class="heading"><h2>预警依据</h2><small>使用基础配置中已保存的范围</small></div>
    <div>{{ scope }}</div>
    <div class="foot">
      <span v-if="defaults.interval">每 {{ defaults.interval }} 分钟同步，手动同步后也会检查</span>
      <span v-else>当前为手动同步，点击「同步数据」后检查</span>
      <span>估值缺失时暂停对应规则</span>
    </div>
    <div v-if="report" class="foot">
      <span>最近检查 {{ stamp(report.checked) }}</span>
      <span v-if="report.currentEnabled">当前余额
        <b :class="{ risk: report.current.low }">{{ report.current.amount === null ? '缺少估值，暂停判断' : money(report.current.amount) }}</b>
      </span>
      <span v-if="report.futureEnabled">{{ report.hours }} 小时后
        <b :class="{ risk: report.future.low }">{{ report.future.amount === null ? '缺少预测，暂停判断' : money(report.future.amount) }}</b>
      </span>
    </div>
  </section>
</template>

<style scoped>
.rule {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 12px;
  margin: 16px 0;
}
.rule label:first-child { min-width: 145px; }
.rule input[type='number'] { width: 100px; }
.rule input:focus-visible { outline: 2px solid var(--blue); }
.foot b.risk { color: var(--red); }
@media (max-width: 560px) {
  .rule label:first-child { width: 100%; }
  .rule input[type='number'] { width: 75px; }
}
</style>
