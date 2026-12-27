<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { loadMonitor, loadReport, saveMonitor, testChannel, type Channel, type Edit, type EventType,
  type MonitorConfig, type Report, type WebhookDraft } from './api/modules/monitor'
import { stamp } from './format'
import MultiSelect from './MultiSelect.vue'
import TemplateEditor from './TemplateEditor.vue'
import WebhookEditor from './WebhookEditor.vue'
import QuotaAlerts from './QuotaAlerts.vue'
import type { Settings } from './api/modules/quota'

type Option = { id: string; name: string }
const props = defineProps<{
  page: string
  accounts: Option[]
  groups: Option[]
  plans: Option[]
  defaults: Settings
  snapshotTime: number
}>()
const events = {
  account_banned: '上游停用或封禁', credentials: '凭据过期或失效', account_unverified: '需要身份验证',
  disabled: '管理员停用', quota_exhausted: '额度耗尽', quota_paused: '额度暂停',
  rate_limited: '限流或错误保护', recovery: '恢复正常',
}
const channels = { serverChan: 'Server 酱 Max', webhook: '自定义 Webhook' }
const config = ref<MonitorConfig>()
const settings = computed(() => config.value?.settings)
const report = ref<Report>()
const delivery = computed(() => props.page === '额度预警' ? report.value?.alerts : report.value)
let reportRevision = 0
const reportError = ref('')
const busy = ref('')
const confirming = shallowRef(false)
const success = ref('')
const failure = ref('')
const test = ref<{ channel: Channel; message: string; failed: boolean }>()
const key = ref('')
const clearKey = ref(false)
const clearWebhook = ref(false)
const replacing = ref(false)
const event = ref<EventType>('abnormal')
const draft = ref<WebhookDraft>(newWebhook())
let timer: number
let reading = false

/** @returns 空白请求草稿，仅在用户主动填入地址或选择替换时提交 */
function newWebhook(): WebhookDraft {
  return { url: '', method: 'POST', query: '', headers: '', format: 'json', body: '' }
}

/** @returns 轮询运行结果，独立于正在编辑的配置，读取失败保留上次结果 */
async function refreshReport() {
  if (reading || document.hidden) return
  const requested = reportRevision
  reading = true
  try {
    const latest = await loadReport()
    if (requested !== reportRevision) return
    report.value = latest
    reportError.value = ''
  } catch (e) {
    if (requested === reportRevision) reportError.value = String(e)
  } finally {
    reading = false
  }
}

/** @param previous 保存前的版本，重载时用于识别旧实例 @returns 当前实例的配置，等待发布时可重新读取 */
async function load(previous?: number) {
  failure.value = ''
  busy.value = '读取配置'
  try {
    const data = await loadMonitor()
    if (data.revision === previous) {
      failure.value = '等待宿主加载新配置，请稍后重新读取'
      return
    }
    config.value = data
  } catch (e) {
    failure.value = String(e)
  } finally {
    busy.value = ''
  }
}

/**
 * @param channel 指定渠道时只发送示例，省略时保存三个分栏
 * @param confirmation 仅在用户确认本次启动风险后传入
 * @returns 测试与保存分别在对应操作旁反馈，取消确认保留草稿
 */
async function submit(channel?: Channel, confirmation?: Edit['compatibilityConfirmation']) {
  if (!config.value || busy.value) return
  success.value = failure.value = ''
  test.value = undefined
  confirming.value = !channel && !!config.value.compatibility && !confirmation
  if (confirming.value) return
  const { settings, revision, hasWebhook } = config.value
  const replace = hasWebhook ? replacing.value : !!draft.value.url || settings.webhook
  const edit: Edit = {
    settings, revision, clearKey: clearKey.value, clearWebhook: clearWebhook.value,
    compatibilityConfirmation: confirmation,
    sendKey: clearKey.value ? undefined : key.value || undefined,
    webhook: replace && !clearWebhook.value ? draft.value : undefined,
  }
  busy.value = channel ? '正在发送测试消息' : '正在保存配置'
  try {
    if (channel) {
      test.value = { channel, message: busy.value, failed: false }
      const result = await testChannel(edit, channel, event.value)
      test.value = { channel, message: result.message, failed: !result.success }
      return
    }
    await saveMonitor(edit)
    key.value = ''
    clearKey.value = clearWebhook.value = replacing.value = false
    draft.value = newWebhook()
    // 实例配置更新会替换插件进程，重新从管理桥读取发布版本与密钥存在标记
    config.value = undefined
    reportRevision++
    report.value = undefined
    reportError.value = ''
    success.value = '已保存监控、推送与预警配置'
    await load(revision)
    await refreshReport()
  } catch (e) {
    if (channel) test.value = { channel, message: String(e), failed: true }
    else failure.value = String(e)
  } finally {
    busy.value = ''
  }
}

// 手动同步完成后立即读取新判断，避免旧余额在预警页停留到下次轮询
watch(() => props.snapshotTime, () => void refreshReport())
// 只在监控、预警或推送分栏打开时轮询摘要，离开参数配置即释放定时器
onMounted(() => {
  void load()
  void refreshReport()
  timer = window.setInterval(refreshReport, 15000)
})
onUnmounted(() => window.clearInterval(timer))
</script>

<template>
  <fieldset v-if="settings && config" class="monitor" :disabled="!!busy">
    <template v-if="page === '账号监控'">
      <section class="panel">
        <div class="heading">
          <h2>账号状态监控</h2>
          <label><input v-model="settings.enabled" type="checkbox" /> 开启监控</label>
        </div>
        <div class="filters">
          <MultiSelect v-model="settings.scope.groups" label="分组" :options="groups" />
          <MultiSelect v-model="settings.scope.plans" label="套餐" :options="plans" />
          <MultiSelect v-model="settings.scope.ids" label="账号" :options="accounts" />
          <select v-model="settings.interval" aria-label="检查间隔">
            <option v-for="n in [1,5,10,15,30,60]" :key="n" :value="n">每 {{ n }} 分钟检查</option>
          </select>
        </div>
        <div class="foot">后台独立检查 CPR 本地账号状态，手动同步额度时仍会运行</div>
      </section>
      <section class="panel">
        <div class="heading"><h2>通知事件</h2></div>
        <div class="checks">
          <label v-for="(label, id) in events" :key="id"><input v-model="settings.events" type="checkbox" :value="id" /> {{ label }}</label>
        </div>
        <div class="foot">
          <label><input v-model="settings.merge" type="checkbox" /> 合并同一轮的变化</label>
          <label><input v-model="settings.initial" type="checkbox" /> 首次开启或变更范围时通知已有异常</label>
        </div>
      </section>
    </template>
    <QuotaAlerts v-else-if="page === '额度预警'" v-model="settings.alerts" :defaults="defaults" :report="report?.alerts" />
    <template v-else>
      <section class="panel editor">
        <div class="heading">
          <h2>Server 酱 Max</h2>
          <label><input v-model="settings.serverChan" type="checkbox" /> 启用 Server 酱</label>
        </div>
        <label>SendKey<input v-model.trim="key" type="password" autocomplete="new-password" :disabled="clearKey" :placeholder="config.hasKey ? '已配置，留空保留原密钥' : 'scx-…'" /></label>
        <div class="actions">
          <label v-if="config.hasKey"><input v-model="clearKey" type="checkbox" /> 清除密钥</label>
          <button :disabled="clearKey" @click="submit('serverChan')">测试 Server 酱</button>
          <span v-if="test?.channel === 'serverChan'" :class="{ risk: test.failed }" role="status">{{ test.message }}</span>
        </div>
      </section>
      <section class="panel editor">
        <div class="heading">
          <h2>自定义 Webhook <small v-if="config.hasWebhook">已配置</small></h2>
          <label><input v-model="settings.webhook" type="checkbox" /> 启用 Webhook</label>
        </div>
        <div v-if="config.hasWebhook" class="filters">
          <label><input v-model="replacing" type="checkbox" :disabled="clearWebhook" /> 替换完整请求</label>
          <label><input v-model="clearWebhook" type="checkbox" /> 清除请求</label>
        </div>
        <WebhookEditor v-if="(!config.hasWebhook || replacing) && !clearWebhook" v-model="draft" />
        <div class="actions"><button :disabled="clearWebhook" @click="submit('webhook')">测试 Webhook</button><small>测试会将所选模板的示例消息发送到目标渠道</small></div>
        <span v-if="test?.channel === 'webhook'" :class="{ risk: test.failed }" role="status">{{ test.message }}</span>
      </section>
      <TemplateEditor v-model="settings.templates" v-model:event="event" :defaults="config.defaults" />
    </template>
    <section class="panel">
      <div class="heading">
        <h2>{{ page === '额度预警' ? '预警推送' : '监控与推送' }}</h2>
        <button v-if="!confirming" class="primary" @click="submit()">保存监控、推送与预警</button>
      </div>
      <div v-if="confirming && config.compatibility" class="notice warn" role="alert">
        <span>{{ config.compatibility.compatibilityWarning }}。保存将重新加载插件，可能启动失败</span>
        <div class="actions">
          <button @click="confirming = false">取消</button>
          <button class="primary" @click="submit(undefined, config.compatibility.compatibilityConfirmation)">确认风险并保存</button>
        </div>
      </div>
      <div v-if="page === '额度预警'" class="filters">
        <span v-if="settings.serverChan">Server 酱 Max</span>
        <span v-if="settings.webhook">自定义 Webhook</span>
        <span v-if="!settings.serverChan && !settings.webhook">请在消息推送中启用渠道</span>
      </div>
      <div v-else-if="report?.checked" class="filters">
        <span>最近检查 {{ stamp(report.checked) }}</span><span>可用 {{ report.available }} / {{ report.total }}</span>
        <span>异常或受限 {{ report.errors }}</span><span>已停用 {{ report.disabled }}</span>
      </div>
      <small v-else>暂无检查记录</small>
      <div v-if="reportError || report?.failure" class="risk">{{ reportError || report?.failure }}</div>
      <div v-if="delivery?.sending" class="risk">最近一轮推送结果待确认</div>
      <div v-for="(item, i) in delivery?.results" :key="i" class="foot" :class="{ risk: !item.success }">
        {{ stamp(item.time) }} · {{ channels[item.channel] }} · {{ item.message }}
      </div>
    </section>
  </fieldset>
  <div v-if="failure" class="notice warn" role="alert">{{ failure }}<button v-if="!config" @click="load()">重新读取</button></div>
  <div v-else-if="!test && (busy || success)" class="notice" role="status">{{ busy || success }}</div>
</template>

<style scoped>
.monitor {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 14px;
  border: 0;
  padding: 0;
  margin: 0;
  min-width: 0;
}
.checks {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(185px,100%), 1fr));
  gap: 12px;
}
.monitor :deep(.editor) { display: grid; gap: 12px; min-width: 0; }
.monitor :deep(.editor .heading) { margin-bottom: 0; }
.monitor :deep(.editor input:not([type='checkbox'])), .monitor :deep(textarea) {
  display: block;
  background: var(--bg);
  color: var(--text);
  width: 100%;
  min-width: 0;
  padding: 9px 12px;
  margin-top: 4px;
  font: inherit;
  border: 0;
  border-radius: 7px;
  resize: vertical;
}
.monitor :deep(.editor input[type='url']) { flex: 1 1 220px; margin: 0; }
.monitor :deep(.editor input:focus-visible), .monitor :deep(textarea:focus-visible) { outline: 2px solid var(--blue); }
.monitor :deep(.editor input:not([type='checkbox']):hover), .monitor :deep(textarea:hover) { box-shadow: 0 0 0 1px var(--blue); }
.monitor :deep(.preview) { white-space: pre-wrap; overflow-wrap: anywhere; background: var(--tint); padding: 14px; border-radius: 8px; }
</style>
