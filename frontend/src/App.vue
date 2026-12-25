<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import {
  RefreshCw,
  CloudDownload,
  Activity,
  Clock3,
  CalendarDays,
  ChartNoAxesCombined,
  TriangleAlert,
} from 'lucide-vue-next'
import { forecast, type Account, type Coverage, type WindowData } from './forecast'
import { stamp, compact, money } from './format'
import {
  directory,
  readQuota,
  refreshQuota,
  saveSettings,
  usage,
  type Settings,
  type Snapshot,
} from './api/modules/quota'
import Trend from './Trend.vue'
import MultiSelect from './MultiSelect.vue'

const accounts = shallowRef<Account[]>([])
const now = ref(0)
const tabs = ['预测概览', '参数配置'] as const
const tab = ref<(typeof tabs)[number]>('预测概览')
const settings = ref<Settings>({
  groups: [],
  ids: [],
  plans: [],
  status: 'enabled',
  model: '',
  days: 28,
  interval: 5,
  auto: true,
})
const defaults = ref<Settings>({ ...settings.value })
const version = ref<number | null>(null)
const initialized = ref(false)
const snapshot = shallowRef<Snapshot>()
const percent = ref(false)
const dark = ref(false)
const busy = ref('')
const error = ref('')
const report = ref('')
const confirmation = ref<Account[]>([])
let timer: number
let disposed = false
const groupOptions = computed(() => {
  const options = new Map<string, { id: string; name: string; count: number }>()
  for (const a of accounts.value) {
    for (const group of a.groups.length ? a.groups : [{ id: '', name: '未分组' }]) {
      const item = options.get(group.id) ?? { ...group, count: 0 }
      item.count++
      options.set(group.id, item)
    }
  }
  return Array.from(options.values(), (g) => ({ id: g.id, name: g.name + ' · ' + g.count }))
})
const plans = computed(() =>
  Array.from(new Set(accounts.value.map((a) => a.planType || '未知')), (id) => ({ id, name: id })),
)
const models = computed(() =>
  Array.from(new Set(accounts.value.flatMap((a) => a.hours.map((h) => h[1])))).sort(),
)
const selected = computed(() => {
  const { groups, ids, plans, status } = settings.value
  return accounts.value.filter(
    (a) =>
      (!status || a.enabled === (status === 'enabled')) &&
      (!ids.length || ids.includes(a.id)) &&
      (!plans.length || plans.includes(a.planType || '未知')) &&
      (!groups.length ||
        (a.groups.length ? a.groups.some((g) => groups.includes(g.id)) : groups.includes(''))),
  )
})
// 配置输入框清空时暂停使用非法天数，避免把未完成的输入误当成全部历史。
const validDays = computed(
  () => Number.isInteger(settings.value.days) && settings.value.days >= 0 && settings.value.days <= 3650,
)
const result = computed(() =>
  forecast(
    accounts.value,
    new Set(selected.value.map((a) => a.id)),
    now.value,
    validDays.value ? settings.value.days : defaults.value.days,
    settings.value.model,
  ),
)
const points = computed(() => result.value.points)
// 切换页面、选择变化或同步替换账号后，旧的上游查询确认不再适用。
watch([selected, tab], () => {
  confirmation.value = []
})
const gap = computed(() => points.value.reduce((s, p) => s + p.gap, 0))
const firstGap = computed(() => points.value.find((p) => p.gap > 0))
const lowest = computed(() =>
  points.value.length ? points.value.reduce((a, b) => (a.available <= b.available ? a : b)) : null,
)
const failed = computed(() => accounts.value.filter((a) => a.error).length)
const expired = (a: Account) => [a.short, a.week].some((w) => w?.reset && w.reset <= now.value)
const expiredList = computed(() => selected.value.filter(expired))
const remaining = (w: WindowData | null) => (w?.used == null ? null : Math.max(0, 100 - w.used))
const windows = (a: Account) => [a.short, a.week]
const units = (n: number, base: number, known: boolean) => {
  if (!known) return '—'
  if (!percent.value) return money(n)
  return base ? ((n * 100) / base).toFixed(1) + '%' : '—'
}
const theme = () => {
  dark.value = window.codexProxyPlugin?.theme === 'dark'
}

/** @param mode 首次打开先恢复快照，主动同步始终重读宿主 @returns 更新本页数据，错误保留在提示栏 */
async function sync(mode: 'open' | 'sync' | 'rebuild' = 'sync') {
  if (busy.value || disposed) return
  error.value = ''
  busy.value = '读取账号'
  try {
    const data = await directory()
    if (!initialized.value) {
      version.value = data.version
      defaults.value = data.settings ?? defaults.value
      settings.value = { ...defaults.value }
      initialized.value = true
    }
    const previous = new Map(accounts.value.map((a) => [a.id, a]))
    const rows = data.accounts.map((a): Account => ({
      hours: [],
      short: null,
      week: null,
      observed: null,
      ...previous.get(a.id),
      ...a,
    }))
    accounts.value = rows
    if (mode === 'open') {
      await readQuota(rows, true, (list, done) => {
        accounts.value = list
        busy.value = '读取快照 ' + done + ' / ' + list.length
      })
      now.value = Date.now()
      const cached = accounts.value.filter((a) => a.asOf)
      if (cached.length === rows.length && cached.length) {
        const last = Math.min(...cached.map((a) => a.asOf!))
        report.value = '已载入 ' + stamp(last) + ' 的缓存'
        if (Date.now() - last < 60_000) return
      }
      if (!defaults.value.auto) return
    }
    busy.value = '同步历史用量'
    const dataSet = await usage(mode === 'rebuild')
    snapshot.value = dataSet
    now.value = dataSet.now
    const withHours = accounts.value.map((a) => ({ ...a, hours: dataSet.hours[a.id] ?? [] }))
    await readQuota(withHours, false, (list, done) => {
      accounts.value = list
      busy.value = '估算额度 ' + done + ' / ' + list.length
    })
    if (report.value.startsWith('已载入')) report.value = ''
  } catch (e) {
    error.value = '同步失败 · ' + String(e)
  } finally {
    busy.value = ''
  }
}

/** @returns 保存当前筛选及自动同步设置，版本冲突保留本地编辑 */
async function save() {
  busy.value = '保存配置'
  error.value = ''
  try {
    const current = { ...settings.value }
    version.value = (await saveSettings(current, version.value)).version
    defaults.value = current
    report.value = '已保存默认配置'
  } catch (e) {
    error.value = '保存失败 · ' + String(e)
  } finally {
    busy.value = ''
  }
}

/** @param coverage 当前周期或采样段的费用计量 @returns 缺失条数及覆盖率，避免少量缺失被舍入为全覆盖 */
function coverageText({ total, missing }: Coverage) {
  const percent = ((total - missing) * 100 / total).toFixed(2)
  return `覆盖 ${percent === '100.00' && missing ? '<100' : percent}% · 缺 ${missing}/${total} 条`
}

/** @param a 账号快照 @param index 依次为短窗和周窗口 @returns 当前窗口可用量或具体缺失原因 */
function showWindow(a: Account, index: number) {
  const w = windows(a)[index]
  if (a.error && !w) return '读取失败'
  if (!w) {
    if (index ? a.weekExpected : a.shortExpected) return '窗口缺失'
    return windows(a)[1 - index]?.confirmed ? '无此窗口' : '暂无观测'
  }
  if (!w.reset || w.used === null) return '观测不完整'
  if (w.reset <= now.value) return '观测已过期'
  if (w.remainingUsd !== null) return money(w.remainingUsd)
  if (a.error) return '读取失败'
  return w.reason ?? '等待有效观测'
}

/** 按确认时的账号清单串行访问上游，每个账号只尝试一次，离开页面后停止发起新查询 */
async function queryUpstream() {
  const targets = confirmation.value
  confirmation.value = []
  const errors: string[] = []
  let done = 0
  for (const a of targets) {
    if (disposed) return
    busy.value = '查询上游 ' + (done + 1) + ' / ' + targets.length
    try {
      await refreshQuota(a.id)
    } catch (e) {
      errors.push(a.name + ' ' + String(e))
    }
    done++
  }
  report.value =
    '上游查询完成 · 成功 ' + (done - errors.length) + '，失败 ' + errors.length + ' ' + errors.join('、')
  busy.value = ''
  await sync()
}

// 页面隐藏期间暂停轮询，恢复可见时补读过期快照。定时任务只读 CPR。
function updateVisible() {
  const minutes = defaults.value.interval
  if (
    initialized.value &&
    minutes &&
    !document.hidden &&
    !confirmation.value.length &&
    Date.now() - now.value >= minutes * 60000
  )
    void sync()
}
onMounted(() => {
  theme()
  window.addEventListener('codex-proxy-themechange', theme)
  document.addEventListener('visibilitychange', updateVisible)
  timer = window.setInterval(updateVisible, 15000)
  void sync('open')
})
// 插件切换或卸载时终止轮询并释放宿主事件监听。
onUnmounted(() => {
  disposed = true
  clearInterval(timer)
  window.removeEventListener('codex-proxy-themechange', theme)
  document.removeEventListener('visibilitychange', updateVisible)
})
</script>

<template>
  <main :class="{ dark }">
    <header>
      <nav aria-label="额度预测页面">
        <button v-for="item in tabs" :key="item" :aria-pressed="item === tab" @click="tab = item">
          {{ item }}
        </button>
      </nav>
      <div class="sync">
        <Clock3 :size="15" />上海时间 · {{ snapshot ? stamp(snapshot.now) + ' 更新' : '本地快照' }}
      </div>
      <div class="actions">
        <button class="primary" :disabled="!!busy" @click="sync()">
          <RefreshCw :size="15" :class="{ spin: busy }" />{{ busy || '同步数据' }}
        </button>
      </div>
    </header>
    <div v-if="error" class="notice warn" role="alert">{{ error }}</div>
    <div v-if="report" class="notice" role="status">
      {{ report }}<button @click="report = ''">关闭</button>
    </div>
    <section class="panel scope">
      <div class="heading">
        <h2>
          {{ tab === '参数配置' ? '默认统计范围' : '额度范围' }}
          <small>已选 {{ selected.length }} / {{ accounts.length }} 个账号</small>
        </h2>
        <button @click="settings = { ...defaults }">恢复默认配置</button>
      </div>
      <div class="filters">
        <MultiSelect v-model="settings.groups" label="分组" :options="groupOptions" />
        <MultiSelect v-model="settings.ids" label="账号" :options="accounts" />
        <MultiSelect v-model="settings.plans" label="套餐" :options="plans" />
        <select v-model="settings.status" aria-label="账号状态">
          <option value="">全部状态</option>
          <option value="enabled">已启用</option>
          <option value="disabled">已停用</option>
        </select>
      </div>
      <div class="filters demand">
        <span>全部账号历史用量</span>
        <select v-model="settings.model" aria-label="需求模型">
          <option value="">全部模型</option>
          <option v-for="m in models" :key="m">{{ m }}</option>
          <option v-if="settings.model && !models.includes(settings.model)" :value="settings.model">
            {{ settings.model }}（暂无用量）
          </option>
        </select>
        <select v-model="settings.days" aria-label="历史参考范围">
          <option v-for="d in new Set([7, 14, 28, 0, settings.days])" :key="d" :value="d">
            {{ d ? '近 ' + d + ' 天' : '全部历史' }}
          </option>
        </select>
        <span v-if="!validDays" class="risk">请输入 0 至 3650 的整数</span>
        <label v-if="tab === '参数配置'"
          >自定义天数 <input v-model.number="settings.days" type="number" min="0" max="3650" />（0
          为全部）</label
        >
      </div>
      <small v-if="settings.status !== 'enabled'">停用账号按重新启用后的容量模拟</small>
    </section>
    <div v-if="failed" class="notice warn">{{ failed }} 个账号额度读取失败，请查看账号额度</div>
    <div v-if="accounts.some((a) => a.cacheError)" class="notice warn">部分缓存保存失败，请查看账号额度</div>
    <template v-if="tab === '参数配置'">
      <section class="panel">
        <div class="heading"><h2>数据同步</h2></div>
        <div class="filters">
          <label><input v-model="settings.auto" type="checkbox" /> 打开页面时同步</label>
          <label
            >页面可见时
            <select v-model="settings.interval" aria-label="自动同步间隔">
              <option v-for="n in [0, 1, 5, 15, 30, 60]" :value="n" :key="n">
                {{ n ? '每 ' + n + ' 分钟' : '手动同步' }}
              </option>
            </select>
          </label>
          <button class="primary" :disabled="!initialized || !!busy || !validDays" @click="save">
            保存为默认配置
          </button>
        </div>
        <div class="foot">自动同步仅读取 CPR 本地记录。默认配置适用于当前插件实例。</div>
      </section>
      <section class="panel">
        <div class="heading">
          <h2>历史缓存</h2>
          <button :disabled="!!busy" @click="sync('rebuild')">重建历史缓存</button>
        </div>
        <div v-if="snapshot" class="filters">
          <span>{{ stamp(snapshot.start) }} 至 {{ stamp(snapshot.now) }}</span>
          <span>{{ snapshot.records.toLocaleString() }} 条用量记录</span>
          <span>全量同步 {{ stamp(snapshot.fullScan) }}</span>
        </div>
        <small v-else>同步后显示历史覆盖范围和记录数</small>
        <div class="foot">筛选变更后自动重算。重建会重新扫描 CPR 留存的全部历史请求。</div>
      </section>
    </template>
    <template v-else>
      <section class="metrics">
        <article>
          <div><Activity :size="17" />当前可用</div>
          <strong>{{ units(result.current, result.capacity, result.count + result.exhausted > 0) }}</strong
          ><small>可模拟 {{ result.count }} / {{ selected.length }} 个账号</small>
        </article>
        <article>
          <div><CalendarDays :size="17" />周剩余额度</div>
          <strong>{{ units(result.weekly, result.weeklyCapacity, result.weekCount > 0) }}</strong
          ><small>周余额已知 {{ result.weekCount }} / {{ selected.length }} 个账号</small>
        </article>
        <article>
          <div><ChartNoAxesCombined :size="17" />7 天预计需求</div>
          <strong>{{ money(result.demand) }}</strong
          ><small>日均 {{ money(result.demand === null ? null : result.demand / 7) }}</small>
        </article>
        <article>
          <div><TriangleAlert :size="17" />预计缺口</div>
          <strong :class="{ risk: gap > 0 }">{{ points.length ? money(gap) : '—' }}</strong
          ><small>{{
            firstGap
              ? '首次缺口时段截至 ' + stamp(firstGap.time)
              : points.length
                ? '预计可满足需求'
                : '等待预测'
          }}</small>
        </article>
      </section>
      <section class="panel">
        <div class="heading">
          <h2>未来 7 天额度走势</h2>
          <div class="switch">
            <button :aria-pressed="!percent" @click="percent = false">金额 USD</button
            ><button :aria-pressed="percent" @click="percent = true">剩余比例</button>
          </div>
        </div>
        <Trend
          v-if="points.length"
          :points="points"
          :dark="dark"
          :percent="percent"
          :capacity="result.capacity"
          :weekly-capacity="result.simulatedWeeklyCapacity"
        />
        <div v-else class="empty">
          {{
            busy ||
            (error
              ? '请重试同步'
              : !selected.length
                ? '当前筛选范围内没有 OpenAI 账号'
                : !result.count
                  ? '暂无可估算账号，请在账号额度中查看原因'
                  : '历史费用样本不足，请扩大历史范围或等待更多记录')
          }}
        </div>
        <div class="foot">
          <span v-if="lowest"
            >小时末最低可用 <b>{{ money(lowest.available) }}</b> · {{ stamp(lowest.time) }}</span
          ><span
            >近 7 天需求回测 WAPE {{ result.wape === null ? '样本不足' : result.wape.toFixed(1) + '%' }}</span
          ><span>今日已记录 {{ compact(result.todayTokens) }} Token</span>
          <span v-if="result.missingHours" class="risk">已跳过 {{ result.missingHours }} 个费用缺失小时</span>
          <span v-if="result.exhausted || result.exhaustedWeeks || result.weeklyCapacity !== result.simulatedWeeklyCapacity">走势仅含可模拟账号</span>
          <span>后续重置按固定周期推算</span>
        </div>
      </section>
      <section class="panel">
        <div class="heading">
          <h2>
            账号额度 <small>{{ selected.length }}</small>
          </h2>
          <div class="actions">
            <button v-if="expiredList.length" :disabled="!!busy" @click="confirmation = expiredList">
              查询已过期账号
            </button>
            <button :disabled="!!busy || !selected.length" @click="confirmation = selected">
              <CloudDownload :size="16" />查询上游额度
            </button>
          </div>
        </div>
        <div v-if="confirmation.length" class="notice warn">
          将通过 CPR 向上游查询 {{ confirmation.length }} 个账号，可能同步账号可用状态
          <div class="actions">
            <button @click="confirmation = []">取消</button
            ><button class="primary" :disabled="!!busy" @click="queryUpstream">确认查询</button>
          </div>
        </div>
        <div class="scroll">
          <table>
            <thead>
              <tr>
                <th>账号 / 分组</th>
                <th>套餐 / 状态</th>
                <th>5 小时剩余 USD</th>
                <th>周剩余 USD</th>
                <th>5 小时剩余 / 重置</th>
                <th>周剩余 / 重置</th>
                <th>观测时间</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="a in selected" :key="a.id">
                <td>
                  {{ a.name }}<small>{{ a.groups.map((g) => g.name).join('、') || '未分组' }}</small>
                  <small v-if="a.error || a.cacheError" class="risk">{{ a.error || a.cacheError }}</small>
                </td>
                <td>
                  {{ a.planType || '未知'
                  }}<small :class="{ enabled: a.enabled }">{{ a.enabled ? '已启用' : '已停用' }}</small>
                </td>
                <!-- 同一账号的两个窗口独立显示，过期或缺失的窗口仅影响对应列与合计资格。 -->
                <td v-for="(w, index) in windows(a)" :key="'usd' + index">
                  <b>{{ showWindow(a, index) }}</b>
                  <small v-if="w?.usedUsd != null">本期已记 {{ money(w.usedUsd) }}</small>
                  <small v-if="w?.cycleCost.missing">本期费用{{ coverageText(w.cycleCost) }}</small>
                  <small v-if="w?.sampleCost.missing" class="risk">预测样本{{ coverageText(w.sampleCost) }}</small>
                  <small v-if="w?.remainingUsd === 0 && w.capacityUsd === null && w.reset && w.reset > now">满额待估算</small>
                  <small v-if="w?.lowSample">样本偏少</small>
                </td>
                <td v-for="(w, index) in windows(a)" :key="'reset' + index">
                  <div v-if="remaining(w) !== null" class="bar">
                    <progress :value="remaining(w) ?? 0" max="100" />{{ remaining(w)?.toFixed(1) }}%
                  </div>
                  <small>{{ stamp(w?.reset ?? null) }}</small>
                </td>
                <td>{{ stamp(a.observed) }}</td>
                <td><button :disabled="!!busy" @click="confirmation = [a]">查询上游</button></td>
              </tr>
            </tbody>
          </table>
          <div v-if="!selected.length" class="empty">当前范围内没有账号</div>
        </div>
        <div class="foot">双窗口按较小余额计入供给，单窗口按实际余额计入。金额按 CPR 记录的美元费用估算，样本偏少或费用缺失时误差可能较大。</div>
      </section>
    </template>
  </main>
</template>
