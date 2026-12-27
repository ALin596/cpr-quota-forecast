import { request } from '../request'
import type { Account } from '../../forecast'

export type EventType = 'abnormal' | 'recovery' | 'batch' | 'quotaLow' | 'quotaRecovery'
export type Channel = 'serverChan' | 'webhook'
export type Message = { title: string; content: string }
export type Templates = Record<EventType, Message>
interface AlertRule {
  enabled: boolean
  threshold: number
}
export interface AlertRules {
  current: AlertRule
  future: AlertRule
  hours: number
  recovery: boolean
}
interface Reading {
  amount: number | null
  low: boolean
}
export interface AlertReport {
  checked: number
  hours: number
  currentEnabled: boolean
  futureEnabled: boolean
  current: Reading
  future: Reading
  sending: boolean
  results: Delivery[]
}
export interface MonitorSettings {
  enabled: boolean
  interval: number
  scope: { ids: string[]; groups: string[]; plans: string[] }
  events: string[]
  initial: boolean
  merge: boolean
  serverChan: boolean
  webhook: boolean
  templates: Templates
  alerts: AlertRules
  started: number
}
interface CompatibilityConfirmation {
  hostFingerprint: string
  instanceId: string
  instanceRevision: number
  artifactSha256: string
}
export interface MonitorConfig {
  settings: MonitorSettings
  revision: number
  compatibility: {
    compatibilityWarning: string
    compatibilityConfirmation: CompatibilityConfirmation
  } | null
  defaults: Templates
  hasKey: boolean
  hasWebhook: boolean
}
export interface WebhookDraft {
  url: string
  method: 'GET' | 'POST'
  query: string
  headers: string
  format: 'json' | 'form' | 'text'
  body: string
}
export interface Delivery {
  channel: Channel
  success: boolean
  time: number
  message: string
}
export interface Report {
  alerts: AlertReport | null
  checked: number
  total: number
  available: number
  disabled: number
  errors: number
  failure: string | null
  sending: boolean
  results: Delivery[]
}
export interface Edit {
  settings: MonitorSettings
  revision: number
  compatibilityConfirmation?: CompatibilityConfirmation
  sendKey?: string
  clearKey: boolean
  clearWebhook: boolean
  webhook?: WebhookDraft
}

/** @returns 当前实例的监控配置及两个渠道的凭据存在标记 */
export function loadMonitor() {
  return request<MonitorConfig>('api/monitor', {})
}

/** @returns 当前 OpenAI 账号目录，手动同步模式下也包含刚添加及已停用的账号 */
export function loadDirectory() {
  return request<Pick<Account, 'id' | 'name' | 'planType' | 'groups'>[]>('api/monitor/accounts', {})
}

/** @returns 上次完整检查的汇总及发送结果 */
export function loadReport() {
  return request<Report>('api/monitor/status', {})
}

/** @param draft 当前编辑中的请求 @returns 解析键值对后的提交内容，格式无效时保留草稿 */
function webhookPayload(draft?: WebhookDraft) {
  if (!draft) return undefined
  try {
    return { ...draft, query: JSON.parse(draft.query || '{}'), headers: JSON.parse(draft.headers || '{}') }
  } catch {
    throw new Error('查询参数和请求头请填写 JSON 字符串键值对')
  }
}

/** @param edit 包含编辑起点版本，只提交显式替换的密钥 @returns 宿主保存结果 */
export function saveMonitor(edit: Edit) {
  return request<{ saved: boolean }>('api/monitor/save', { ...edit, webhook: webhookPayload(edit.webhook) })
}

/** @param edit 尚未保存的草稿 @param channel 单个目标渠道 @param event 示例场景 @returns 该渠道的实际受理结果 */
export function testChannel(edit: Edit, channel: Channel, event: EventType) {
  return request<Delivery>('api/monitor/test', {
    ...edit, channel, event, webhook: channel === 'webhook' ? webhookPayload(edit.webhook) : undefined,
  })
}

/** @param templates 当前编辑的消息模板 @param event 要预览的场景 @returns 使用示例账号渲染的纯文本 */
export function previewMessage(templates: Templates, event: EventType) {
  return request<Message>('api/monitor/preview', { templates, event })
}
