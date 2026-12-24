interface Bridge {
  theme: 'light' | 'dark'
  request(config: {
    method: string
    path: string
    contentType: string
    body: string
  }): Promise<{ status: number; body: ArrayBuffer }>
}

declare global {
  interface Window {
    codexProxyPlugin?: Bridge
  }
}

/** @param path 插件注册的管理路由 @param body 发送给宿主桥的业务参数 @returns 当前插件的 JSON 响应 */
export async function request<T>(path: string, body: object): Promise<T> {
  const host = window.codexProxyPlugin
  if (!host) throw new Error('请在 CPR 管理端打开额度预测插件')
  const reply = await host.request({
    method: 'POST',
    path,
    contentType: 'application/json',
    body: JSON.stringify(body),
  })
  const result = JSON.parse(new TextDecoder().decode(reply.body))
  if (reply.status !== 200) throw new Error(result.message || '宿主读取失败')
  return result
}
