import { request } from '../request'
import type { Account } from '../../forecast'

type Identity = Pick<Account, 'id' | 'name' | 'provider' | 'enabled' | 'groups'>
type Stats = Omit<Account, keyof Identity>

/** @param id 明确选中的账号 @returns 上游查询完成标记 */
export function refreshQuota(id: string) {
  return request<{ ok: boolean }>('api/refresh', { account_id: id })
}

/** @param progress 已完成账号数量提示 @returns 全部账号本轮观测及服务端同步时刻 */
export async function loadAccounts(progress: (message: string) => void) {
  const { accounts, now } = await request<{ accounts: Identity[]; now: number }>('api/sync', {})
  const list: Account[] = []
  // 按小批次并发读取，单个账号缺少额度能力时保留账号和错误说明。
  for (let i = 0; i < accounts.length; i += 4) {
    progress('读取额度 ' + i + ' / ' + accounts.length)
    const batch = await Promise.all(
      accounts.slice(i, i + 4).map(async (a) => {
        try {
          const stats = await request<Stats>('api/quota', { account_id: a.id })
          return { ...a, ...stats }
        } catch (e) {
          return { ...a, short: null, week: null, hours: [], observed: null, error: String(e) }
        }
      }),
    )
    list.push(...batch)
  }
  return { list, now }
}
