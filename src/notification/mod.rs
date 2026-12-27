//! 发送结果只记录渠道和安全摘要，携带密钥的请求与第三方响应留在当前调用内
mod serverchan;
pub mod template;
pub mod webhook;

use crate::host::invalid;
use gateway_plugin_sdk::{PluginFault, call::host::HttpRequest, client::HostClient};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use template::Variables;
use webhook::Webhook;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Channel {
    ServerChan,
    Webhook,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    pub channel: Channel,
    pub time: i64,
    pub success: bool,
    pub message: String,
}

pub struct Secrets {
    pub send_key: Option<String>,
    pub webhook: Option<Webhook>,
}

impl Secrets {
    pub fn request(
        &self,
        channel: Channel,
        vars: &Variables,
    ) -> Result<(HttpRequest, Vec<u8>), PluginFault> {
        match channel {
            Channel::ServerChan => serverchan::request(
                self.send_key
                    .as_deref()
                    .ok_or_else(|| invalid("请先填写 SendKey"))?,
                vars,
            ),
            Channel::Webhook => self
                .webhook
                .as_ref()
                .ok_or_else(|| invalid("请先填写 Webhook 请求"))?
                .request(vars),
        }
    }

    pub async fn send(&self, host: &HostClient, channel: Channel, vars: &Variables) -> Delivery {
        let result =
            tokio::time::timeout(Duration::from_secs(10), self.transmit(host, channel, vars))
                .await
                .unwrap_or_else(|_| Err("推送超时，接收情况未知".into()));
        Delivery {
            channel,
            time: crate::snapshot::now_ms(),
            success: result.is_ok(),
            message: result.unwrap_or_else(|message| message),
        }
    }

    async fn transmit(
        &self,
        host: &HostClient,
        channel: Channel,
        vars: &Variables,
    ) -> Result<String, String> {
        let (request, body) = self.request(channel, vars).map_err(|e| e.message)?;
        let mut response = host
            .http(request, body)
            .await
            .map_err(|_| "推送请求失败，请检查地址和网络")?;
        let status = response.status;
        if matches!(channel, Channel::ServerChan) && status == 200 {
            let data = response
                .body
                .collect(64 * 1024)
                .await
                .map_err(|_| "读取 Server 酱响应失败")?;
            let value: Value =
                serde_json::from_slice(&data).map_err(|_| "Server 酱响应格式异常")?;
            if !value["message_id"].is_number()
                && value["message_id"].as_str().is_none_or(str::is_empty)
            {
                return Err("Server 酱未返回消息编号".into());
            }
        } else {
            response
                .body
                .close()
                .await
                .map_err(|_| "关闭推送响应失败")?;
            if matches!(channel, Channel::ServerChan) || !(200..300).contains(&status) {
                return Err(format!("推送失败（HTTP {status}）"));
            }
        }
        Ok(format!("已受理（HTTP {status}）"))
    }
}
