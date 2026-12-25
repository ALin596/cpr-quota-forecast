import { request } from '../request'
import type { Account } from '../../forecast'

export interface Settings {
  groups: string[]
  ids: string[]
  plans: string[]
  status: string
  model: string
  days: number
  interval: number
  auto: boolean
}
export interface Snapshot {
  now: number
  fullScan: number
  records: number
  start: number | null
  hours: Record<string, Account['hours']>
}
type Identity = Pick<Account, 'id' | 'name' | 'planType' | 'enabled' | 'groups'>
type Stats = Omit<Account, keyof Identity>

/** @returns 宿主当前账号和实例默认配置，首次安装配置为空 */
export function directory() {
  return request<{ accounts: Identity[]; settings: Settings | null; version: number | null }>(
    'api/accounts',
    {},
  )
}

/** @param settings 当前筛选与同步偏好 @param version 编辑时版本 @returns 保存后的版本，冲突时由宿主拒绝覆盖 */
export function saveSettings(settings: Settings, version: number | null) {
  return request<{ version: number }>('api/settings', { settings, version })
}

/** @param rebuild 是否重建历史 @returns 全部账号按完成小时归集的用量 */
export function usage(rebuild: boolean) {
  return request<Snapshot>(rebuild ? 'api/rebuild' : 'api/sync', {})
}

/** @param id 明确选中的账号 @returns 上游查询完成标记 */
export function refreshQuota(id: string) {
  return request<{ ok: boolean }>('api/refresh', { account_id: id })
}

/** @param rows 全量账号 @param preview 首屏优先使用缓存 @param publish 每批完成即展示 @returns 更新后的账号集合 */
export async function readQuota(
  rows: Account[],
  preview: boolean,
  publish: (list: Account[], done: number) => void,
) {
  const list = rows.slice()
  // 限制宿主并发，额度读取失败仍保留该账号已同步的小时需求。
  for (let i = 0; i < rows.length; i += 4) {
    const batch = await Promise.all(
      rows.slice(i, i + 4).map(async (a): Promise<Account> => {
        try {
          const stats = await request<Stats>(preview ? 'api/preview' : 'api/quota', { account_id: a.id })
          return {
            ...a,
            error: undefined,
            cacheError: undefined,
            ...stats,
            hours: preview ? stats.hours : a.hours,
          }
        } catch (e) {
          return { ...a, short: null, week: null, observed: null, error: String(e) }
        }
      }),
    )
    list.splice(i, batch.length, ...batch)
    publish(list.slice(), i + batch.length)
  }
  return list
}
