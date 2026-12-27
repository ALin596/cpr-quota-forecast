import { request } from '../request'
import type { Account, Prediction } from '../../forecast'

export interface Settings {
  groups: string[]
  ids: string[]
  plans: string[]
  status: string
  model: string
  days: number
  interval: number
}
export interface Snapshot {
  now: number
  accounts: Account[]
  fullScan?: number
  records?: number
  start?: number | null
}

interface SnapshotResponse {
  snapshot?: Snapshot
  settings?: Settings | null
  version?: number | null
  running: boolean
  progress: [number, number] | null
  error: string | null
  warning: string | null
  alertError: string | null
}

export type Action = 'snapshot' | 'sync' | 'rebuild' | 'afterRefresh'

/** @param now 页面快照毫秒时间 @param settings 临时预览条件 @returns 已发布快照对应的预测，跨轮返回 null */
export function loadForecast(now: number, settings: Settings) {
  return request<Prediction | null>('api/forecast', { now, settings })
}

/**
 * @param action 读取快照、手动同步、全量重建或上游查询后补读
 * @param since 已展示快照的时间戳，未变化时仅返回同步状态
 * @returns 当前实例最近一次完整预测和同步状态
 */
export function loadSnapshot(action: Action, since?: number) {
  const afterRefresh = action === 'afterRefresh'
  return request<SnapshotResponse>(afterRefresh ? 'api/sync' : 'api/' + action, { since, afterRefresh })
}

/** @param settings 当前筛选与同步偏好 @param version 编辑时版本 @returns 保存后的版本，冲突时由宿主拒绝覆盖 */
export function saveSettings(settings: Settings, version: number | null) {
  return request<{ version: number }>('api/settings', { settings, version })
}

/** @param id 明确选中的账号 @returns 上游查询完成标记 */
export function refreshQuota(id: string) {
  return request<{ ok: boolean }>('api/refresh', { account_id: id })
}
