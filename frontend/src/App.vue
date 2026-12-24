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
import { available, forecast, type Account, type WindowData } from './forecast'
import { stamp, compact } from './format'
import { loadAccounts, refreshQuota } from './api/modules/quota'
import Trend from './Trend.vue'
import MultiSelect from './MultiSelect.vue'

const accounts = shallowRef<Account[]>([])
const now = ref(0)
const groups = ref<string[]>([])
const ids = ref<string[]>([])
const status = ref('enabled')
const model = ref('')
const days = ref(28)
const allDemand = ref(false)
const percent = ref(false)
const dark = ref(false)
const busy = ref('')
const error = ref('')
const report = ref('')
const confirmation = ref<Account[]>([])
let timer: number
let disposed = false
const groupOptions = computed(() =>
  Array.from(new Set(accounts.value.flatMap((a) => (a.groups.length ? a.groups : ['']))))
    .sort()
    .map((id) => ({ id, name: id || '未分组' })),
)
const models = computed(() =>
  Array.from(new Set(accounts.value.flatMap((a) => a.hours.map((h) => h[1])))).sort(),
)
const selected = computed(() =>
  accounts.value.filter(
    (a) =>
      (!status.value || a.enabled === (status.value === 'enabled')) &&
      (!ids.value.length || ids.value.includes(a.id)) &&
      (!groups.value.length ||
        (a.groups.length ? a.groups : ['']).some((g) => groups.value.includes(g))),
  ),
)
const result = computed(() =>
  forecast(
    selected.value,
    allDemand.value ? accounts.value : selected.value,
    now.value,
    days.value,
    model.value,
  ),
)
const points = computed(() => result.value.points)
// 选择变化或同步替换了账号集合后，旧的上游查询确认不再适用。
watch(selected, () => {
  confirmation.value = []
})
const gap = computed(() => points.value.reduce((s, p) => s + p.gap, 0))
const firstGap = computed(() => points.value.find((p) => p.gap >= 0.5))
const lowest = computed(() =>
  points.value.length ? points.value.reduce((a, b) => (a.available <= b.available ? a : b)) : null,
)
const failed = computed(() => accounts.value.filter((a) => a.error).length)
const expired = (a: Account) => [a.short, a.week].some((w) => w?.reset && w.reset <= now.value)
const expiredList = computed(() => selected.value.filter(expired))
const remaining = (w: WindowData | null) => (w?.used == null ? null : Math.max(0, 100 - w.used))
const windows = (a: Account) => [a.short, a.week]
const units = (n: number, base: number) =>
  !base ? '—' : percent.value ? ((n * 100) / base).toFixed(1) + '%' : compact(n)
const theme = () => {
  dark.value = window.codexProxyPlugin?.theme === 'dark'
}

/** 全量首读和增量刷新共用入口。成功后才整体替换，失败保留上次同步时间 */
async function sync() {
  if (busy.value || disposed) return
  error.value = ''
  busy.value = '同步历史用量'
  try {
    const snapshot = await loadAccounts((message) => {
      busy.value = message
    })
    accounts.value = snapshot.list.filter((a) => a.provider === 'openai')
    now.value = snapshot.now
  } catch (e) {
    error.value = '同步失败 · ' + String(e)
  } finally {
    busy.value = ''
  }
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
  if (!document.hidden && !confirmation.value.length && Date.now() - now.value >= 300000) void sync()
}
onMounted(() => {
  theme()
  window.addEventListener('codex-proxy-themechange', theme)
  document.addEventListener('visibilitychange', updateVisible)
  timer = window.setInterval(() => {
    if (!document.hidden && !confirmation.value.length) void sync()
  }, 300000)
  void sync()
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
      <div class="sync">
        <Clock3 :size="15" />上海时间 · {{ now ? stamp(now) + ' 更新' : '等待同步' }}
      </div>
      <div class="actions">
        <button :disabled="!!busy || !selected.length" @click="confirmation = selected">
          <CloudDownload :size="16" />查询上游额度
        </button>
        <button class="primary" :disabled="!!busy" @click="sync">
          <RefreshCw :size="15" :class="{ spin: busy }" />{{ busy || '刷新数据' }}
        </button>
      </div>
    </header>
    <div v-if="error" class="notice warn" role="alert">{{ error }}</div>
    <div v-if="report" class="notice" role="status">
      {{ report }}<button @click="report = ''">关闭</button>
    </div>
    <div v-if="confirmation.length" class="notice warn">
      将通过 CPR 向上游查询 {{ confirmation.length }} 个账号，可能同步账号可用状态
      <div class="actions">
        <button @click="confirmation = []">取消</button
        ><button class="primary" :disabled="!!busy" @click="queryUpstream">确认查询</button>
      </div>
    </div>
    <section class="filters">
      <MultiSelect v-model="groups" label="分组" :options="groupOptions" />
      <MultiSelect v-model="ids" label="账号" :options="accounts" />
      <select v-model="status" aria-label="账号状态">
        <option value="">全部状态</option>
        <option value="enabled">已启用</option>
        <option value="disabled">已停用</option>
      </select>
      <select v-model="model" aria-label="需求模型">
        <option value="">全部模型</option>
        <option v-for="m in models" :key="m">{{ m }}</option>
      </select>
      <select v-model="days" aria-label="历史参考范围">
        <option v-for="d in [7, 14, 28, 0]" :key="d" :value="d">
          {{ d ? '近 ' + d + ' 天' : '全部历史' }}
        </option>
      </select>
      <label class="check"><input v-model="allDemand" type="checkbox" />承接全部账号需求</label>
    </section>
    <div v-if="failed" class="notice warn">{{ failed }} 个账号读取失败，需求和容量统计可能不完整</div>
    <div v-if="model || status !== 'enabled'" class="notice">
      {{ model ? '模型仅筛选需求，容量按历史模型组合折算。' : ''
      }}{{ status !== 'enabled' ? '停用账号按重新启用后的容量模拟' : '' }}
    </div>
    <section class="metrics">
      <article>
        <div><Activity :size="17" />当前可用</div>
        <strong>{{ units(result.current, result.capacity) }}</strong
        ><small>可估算 {{ result.count }} / {{ selected.length }} 个账号</small>
      </article>
      <article>
        <div><CalendarDays :size="17" />周剩余额度</div>
        <strong>{{ units(result.weekly, result.weeklyCapacity) }}</strong
        ><small>{{ expiredList.length }} 个账号观测已过期</small>
      </article>
      <article>
        <div><ChartNoAxesCombined :size="17" />7 天预计需求</div>
        <strong>{{ compact(result.demand) }}</strong
        ><small>日均 {{ result.demand === null ? '—' : compact(result.demand / 7) }} Token</small>
      </article>
      <article>
        <div><TriangleAlert :size="17" />预计缺口</div>
        <strong :class="{ risk: gap >= 0.5 }">{{ points.length ? compact(gap) : '—' }}</strong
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
          <button :aria-pressed="!percent" @click="percent = false">Token</button
          ><button :aria-pressed="percent" @click="percent = true">剩余比例</button>
        </div>
      </div>
      <Trend
        v-if="points.length"
        :points="points"
        :dark="dark"
        :percent="percent"
        :capacity="result.capacity"
        :weekly-capacity="result.weeklyCapacity"
      />
      <div v-else class="empty">
        {{
          busy ||
          (error
            ? '请重试同步'
            : !selected.length
              ? '当前筛选范围内没有 OpenAI 账号'
              : !result.count
                ? '缺少可估算的双窗口样本，请检查下方观测和重置时间'
                : '历史小时样本不足，请扩大需求范围或等待更多记录')
        }}
      </div>
      <div class="foot">
        <span v-if="lowest"
          >小时末最低可用 <b>{{ compact(lowest.available) }} Token</b> · {{ stamp(lowest.time) }}</span
        ><span
          >近 7 天需求回测 WAPE
          {{ result.wape === null ? '样本不足' : result.wape.toFixed(1) + '%' }}</span
        ><span>后续重置按固定周期推算</span>
      </div>
    </section>
    <section class="panel">
      <div class="heading">
        <h2>
          账号额度 <small>{{ selected.length }}</small>
        </h2>
        <button v-if="expiredList.length" :disabled="!!busy" @click="confirmation = expiredList">
          查询已过期账号
        </button>
      </div>
      <div class="scroll">
        <table>
          <thead>
            <tr>
              <th>账号 / 分组</th>
              <th>状态</th>
              <th>5 小时剩余 / 重置</th>
              <th>周剩余 / 重置</th>
              <th>预计可用 Token</th>
              <th>观测时间</th>
              <th>容量样本</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="a in selected" :key="a.id">
              <td>
                {{ a.name }}<small>{{ a.groups.join('、') || '未分组' }}</small>
              </td>
              <td>
                <span :class="{ enabled: a.enabled }">{{ a.enabled ? '已启用' : '已停用' }}</span>
              </td>
              <td v-for="(w, index) in windows(a)" :key="index">
                <div class="bar">
                  <progress :value="remaining(w) ?? 0" max="100" />{{
                    remaining(w) === null ? '—' : remaining(w)?.toFixed(1) + '%'
                  }}
                </div>
                <small>{{ stamp(w?.reset ?? null) }}</small>
              </td>
              <td>{{ compact(available(a, now)) }}</td>
              <td>{{ stamp(a.observed) }}</td>
              <td :class="{ risk: expired(a) || a.error }">
                {{
                  a.error ||
                  (expired(a)
                    ? '已过期'
                    : available(a, now) === null
                      ? '样本或窗口不足'
                      : a.short!.samples + ' / ' + a.week!.samples + ' 段')
                }}
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <div class="foot">分组显示 CPR 分组 ID · 样本依次为 5 小时和周窗口 · 仅汇总双窗口可估算账号</div>
    </section>
  </main>
</template>
