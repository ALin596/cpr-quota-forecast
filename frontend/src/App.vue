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
import { usePrediction, type Account, type Coverage, type WindowData } from './forecast'
import { stamp, compact, money } from './format'
import {
  loadSnapshot,
  loadForecast,
  type Action,
  refreshQuota,
  saveSettings,
  type Settings,
  type Snapshot,
} from './api/modules/quota'
import Trend from './Trend.vue'
import MultiSelect from './MultiSelect.vue'
import MonitorSettings from './MonitorSettings.vue'
import { loadDirectory } from './api/modules/monitor'

const snapshot = shallowRef<Snapshot>()
const accounts = computed(() => snapshot.value?.accounts ?? [])
const now = computed(() => snapshot.value?.now ?? 0)
const tabs = ['预测概览', '参数配置'] as const
const sections = ['基础配置', '账号监控', '消息推送', '额度预警'] as const
const section = ref<(typeof sections)[number]>('基础配置')
const tab = ref<(typeof tabs)[number]>('预测概览')
const settings = ref<Settings>({
  groups: [],
  ids: [],
  plans: [],
  status: 'enabled',
  model: '',
  days: 28,
  interval: 5,
})
const defaults = ref<Settings>({ ...settings.value })
const version = ref<number | null>(null)
const initialized = ref(false)
const running = ref(false)
const progress = ref('')
const syncError = ref('')
const alertError = ref('')
let reading = false
let requestId = 0
const percent = ref(false)
const dark = ref(false)
const busy = ref('')
const error = ref('')
const report = ref('')
const confirmation = ref<Account[]>([])
let timer: number
let lastCheck = Date.now()
let disposed = false
const monitoring = computed(() => tab.value === '参数配置' && section.value !== '基础配置')
const directory = shallowRef<Awaited<ReturnType<typeof loadDirectory>>>()
const directoryError = ref('')
// 监控范围按当前目录选取，离开配置页后丢弃迟到的响应，避免覆盖预测快照的筛选项
watch(monitoring, async (active, _, onCleanup) => {
  directory.value = undefined
  directoryError.value = ''
  if (!active) return
  let stale = false
  onCleanup(() => { stale = true })
  try {
    const items = await loadDirectory()
    if (!stale) directory.value = items
  } catch (e) {
    if (!stale) directoryError.value = '读取监控目录失败 · ' + String(e)
  }
})
const choices = computed(() => directory.value ?? accounts.value)
const groupOptions = computed(() => {
  const options = new Map<string, { id: string; name: string; count: number }>()
  for (const a of choices.value) {
    for (const group of a.groups.length ? a.groups : [{ id: '', name: '未分组' }]) {
      const item = options.get(group.id) ?? { ...group, count: 0 }
      item.count++
      options.set(group.id, item)
    }
  }
  return Array.from(options.values(), (g) => ({ id: g.id, name: g.name + ' · ' + g.count }))
})
const plans = computed(() =>
  Array.from(new Set(choices.value.map((a) => a.planType || '未知')), (id) => ({ id, name: id })),
)
const models = computed(() =>
  Array.from(new Set(accounts.value.flatMap((a) => a.hours.map((h) => h[1])))).sort(),
)
// 配置输入框清空时暂停使用非法天数，避免把未完成的输入误当成全部历史。
const validDays = computed(
  () => Number.isInteger(settings.value.days) && settings.value.days >= 0 && settings.value.days <= 3650,
)
const filter = computed(() => ({
  ...settings.value,
  days: validDays.value ? settings.value.days : defaults.value.days,
}))
const { result, failure: forecastError, retry } = usePrediction(
  now, filter, loadForecast, () => void sync('snapshot'),
)
const selected = computed(() => {
  const ids = new Set(result.value?.selectedIds)
  return accounts.value.filter(a => ids.has(a.id))
})
const points = computed(() => result.value?.points ?? [])
// 切换页面、选择变化或同步替换账号后，旧的上游查询确认不再适用。
watch([selected, tab], () => {
  confirmation.value = []
})
const gap = computed(() => points.value.reduce((s, p) => s + p.gap, 0))
const firstGap = computed(() => points.value.find((p) => p.gap > 0))
const lowest = computed(() =>
  points.value.length ? points.value.reduce((a, b) => (a.available <= b.available ? a : b)) : null,
)
const expired = (a: Account) => [a.short, a.week].some((w) => w?.reset && w.reset <= now.value)
const expiredList = computed(() => selected.value.filter(expired))
const remaining = (w: WindowData | null) => (w?.used == null ? null : Math.max(0, 100 - w.used))
const sourceLabels = { history: '历史估算', blended: '校准中', current: '本期估算' }
const windows = (a: Account) => [a.short, a.week]
const units = (n: number, base: number, known: boolean) => {
  if (!known) return '—'
  if (!percent.value) return money(n)
  return base ? ((n * 100) / base).toFixed(1) + '%' : '—'
}
const theme = () => {
  dark.value = window.codexProxyPlugin?.theme === 'dark'
}

/**
 * @param action 页面轮询只读取已发布版本，手动操作才要求宿主执行同步
 * @returns 同一轮的账号和预测基准时间一起切换，失败时保留上一轮
 */
async function sync(action: Action = 'sync') {
  if (busy.value || disposed || (reading && action === 'snapshot')) return
  const id = ++requestId
  const polling = action === 'snapshot'
  if (polling) reading = true
  else {
    error.value = ''
    busy.value = action === 'rebuild' ? '重建历史缓存' : '同步数据'
  }
  try {
    const data = await loadSnapshot(action, now.value || undefined)
    // 手动操作可能在轮询请求返回前完成，旧响应不能覆盖更新的版本。
    if (disposed || id !== requestId || (polling && busy.value)) return
    if (!initialized.value) {
      version.value = data.version ?? null
      defaults.value = data.settings ?? defaults.value
      settings.value = { ...defaults.value }
      initialized.value = true
    }
    running.value = data.running
    alertError.value = data.alertError || ''
    progress.value = data.progress ? data.progress.join(' / ') : ''
    syncError.value = data.error
      ? '同步失败 · ' + data.error
      : data.warning ? '快照保存失败 · ' + data.warning : ''
    if (data.snapshot) snapshot.value = data.snapshot
  } catch (e) {
    if (!disposed && id === requestId) {
      syncError.value = (polling ? '读取快照失败 · ' : '同步失败 · ') + String(e)
    }
  } finally {
    if (polling) reading = false
    else busy.value = ''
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
  if (!w) {
    if (index ? a.weekExpected : a.shortExpected) return '窗口缺失'
    return windows(a)[1 - index]?.confirmed ? '无此窗口' : '暂无观测'
  }
  if (!w.reset || w.used === null) return '观测不完整'
  if (w.reset <= now.value) return '观测已过期'
  if (w.remainingUsd !== null) return money(w.remainingUsd)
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
  await sync('afterRefresh')
}

// 页面恢复可见时追上最新版本，后台维护由宿主独立调度。
function updateVisible() {
  if (!document.hidden && !confirmation.value.length) void sync('snapshot')
}
onMounted(() => {
  theme()
  window.addEventListener('codex-proxy-themechange', theme)
  document.addEventListener('visibilitychange', updateVisible)
  timer = window.setInterval(() => {
    const waiting = !snapshot.value && defaults.value.interval && !syncError.value
    if (running.value || waiting || Date.now() - lastCheck >= 15000) {
      lastCheck = Date.now()
      updateVisible()
    }
  }, 2000)
  void sync('snapshot')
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
        <button class="primary" :disabled="!!busy || running" @click="sync()">
          <RefreshCw :size="15" :class="{ spin: busy || running }" />{{ busy || (running ? '后台同步中 ' + progress : '同步数据') }}
        </button>
      </div>
    </header>
    <div v-if="error" class="notice warn" role="alert">{{ error }}</div>
    <div v-if="syncError" class="notice warn" role="alert">{{ syncError }}</div>
    <div v-if="alertError" class="notice warn" role="alert">额度预警检查失败 · {{ alertError }}</div>
    <div v-if="report" class="notice" role="status">
      {{ report }}<button @click="report = ''">关闭</button>
    </div>
    <nav v-if="tab === '参数配置'" aria-label="配置分类">
      <button v-for="item in sections" :key="item" :aria-pressed="item === section" @click="section = item">
        {{ item }}
      </button>
    </nav>
    <section v-if="tab === '预测概览' || section === '基础配置'" class="panel scope">
      <div class="heading">
        <h2>
          {{ tab === '参数配置' ? '默认统计范围' : '额度范围' }}
          <small v-if="result">已选 {{ selected.length }} / {{ accounts.length }} 个账号</small>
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
    <div v-if="directoryError" class="notice warn" role="alert">{{ directoryError }}</div>
    <MonitorSettings
      v-if="monitoring"
      :page="section"
      :accounts="choices"
      :plans="plans"
      :groups="groupOptions"
      :defaults="defaults"
      :snapshot-time="now"
    />
    <template v-else-if="tab === '参数配置'">
      <section class="panel">
        <div class="heading"><h2>数据同步</h2></div>
        <div class="filters">
          <label
            >后台同步
            <select v-model="settings.interval" aria-label="自动同步间隔">
              <option v-for="n in [0, 1, 5, 10, 15, 30, 60]" :value="n" :key="n">
                {{ n ? '每 ' + n + ' 分钟' : '手动同步' }}
              </option>
            </select>
          </label>
          <button class="primary" :disabled="!initialized || !!busy || !validDays" @click="save">
            保存为默认配置
          </button>
        </div>
        <div class="foot">关闭页面后仍按所选间隔读取 CPR 本地记录，选择手动同步可关闭后台更新</div>
      </section>
      <section class="panel">
        <div class="heading">
          <h2>历史缓存</h2>
          <button :disabled="!!busy || running" @click="sync('rebuild')">重建历史缓存</button>
        </div>
        <div v-if="snapshot?.records != null" class="filters">
          <span>{{ stamp(snapshot.start ?? null) }} 至 {{ stamp(snapshot.now) }}</span>
          <span>{{ snapshot.records.toLocaleString() }} 条用量记录</span>
          <span>全量同步 {{ stamp(snapshot.fullScan ?? null) }}</span>
        </div>
        <small v-else>同步后显示历史覆盖范围和记录数</small>
        <div class="foot">筛选变更后自动重算。重建会重新扫描 CPR 留存的全部历史请求。</div>
      </section>
    </template>
    <div v-else-if="!snapshot" class="empty" role="status">
      {{ busy || (running || (!syncError && (!initialized || defaults.interval))
        ? '正在准备完整预测数据'
        : '暂无完整快照，请同步数据') }}
    </div>
    <div v-else-if="forecastError" class="notice warn" role="alert">
      预测失败 · {{ forecastError }}<button @click="retry">重新计算</button>
    </div>
    <div v-else-if="!result" class="empty" role="status">正在计算预测</div>
    <template v-else>
      <section class="metrics">
        <article>
          <div><Activity :size="17" />当前可用</div>
          <strong>{{ units(result.current, result.capacity, result.count + result.exhausted > 0) }}</strong
          ><small>
            可模拟 {{ result.count }} / {{ selected.length }} 个账号
            <span v-if="result.historyCount"> · {{ result.historyCount }} 个参考历史满额</span>
          </small>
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
                </td>
                <td>
                  {{ a.planType || '未知' }}
                  <small v-if="a.status === 'error'" class="risk">凭据错误</small>
                  <small v-else :class="{ enabled: a.enabled }">{{ a.enabled ? '已启用' : '已停用' }}</small>
                </td>
                <!-- 凭据错误时两个窗口都可能残留上次成功的读数，整行隐藏余额和重置进度 -->
                <td v-if="a.status === 'error'" colspan="4">未计入当前可用和周剩余额度</td>
                <template v-else>
                  <td v-for="(w, index) in windows(a)" :key="'usd' + index">
                    <b>{{ showWindow(a, index) }}</b>
                    <small v-if="w?.source">
                      {{ sourceLabels[w.source] }}<template v-if="w.source === 'blended'"> · 已采样 {{ w.sampledPercent.toFixed(1) }}%</template>
                      <template v-if="w.lowSample"> · 样本偏少</template>
                    </small>
                    <small v-if="w?.usedUsd != null">本期已记 {{ money(w.usedUsd) }}</small>
                    <small v-if="w?.cycleCost.missing">本期费用{{ coverageText(w.cycleCost) }}</small>
                    <small v-if="w?.sampleCost.missing" class="risk">预测样本{{ coverageText(w.sampleCost) }}</small>
                    <small v-if="w?.remainingUsd === 0 && w.capacityUsd === null && w.reset && w.reset > now">满额待估算</small>
                  </td>
                  <td v-for="(w, index) in windows(a)" :key="'reset' + index">
                    <div v-if="remaining(w) !== null" class="bar">
                      <progress :value="remaining(w) ?? 0" max="100" />{{ remaining(w)?.toFixed(1) }}%
                    </div>
                    <small>{{ stamp(w?.reset ?? null) }}</small>
                  </td>
                </template>
                <td>{{ stamp(a.observed) }}</td>
                <td><button :disabled="!!busy" @click="confirmation = [a]">查询上游</button></td>
              </tr>
            </tbody>
          </table>
          <div v-if="!selected.length" class="empty">当前范围内没有账号</div>
        </div>
        <div class="foot">双窗口按较小余额计入供给。重置后优先沿用历史满额，本期有效采样从 5 到 10 个百分点逐步校准。费用缺失时估算可能偏低</div>
      </section>
    </template>
  </main>
</template>
