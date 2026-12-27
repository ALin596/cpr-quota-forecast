//! Webhook 按 URL、请求头和正文的实际编码位置展开模板
use super::template::{Variables, render};
use crate::host::invalid;
use gateway_plugin_sdk::{PluginFault, call::host::HttpRequest};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Webhook {
    method: String,
    url: String,
    query: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    format: String,
    body: String,
}

fn encode(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

fn pairs(fields: &BTreeMap<String, String>, vars: &Variables) -> Result<String, PluginFault> {
    let mut items = Vec::new();
    for (name, value) in fields {
        items.push(format!(
            "{}={}",
            encode(name),
            encode(&render(value, vars)?)
        ));
    }
    Ok(items.join("&"))
}

// 先解析 JSON，再替换字符串值，账号名称中的引号和换行由序列化器转义
fn fill(value: &mut Value, vars: &Variables) -> Result<(), PluginFault> {
    match value {
        Value::String(text) => *text = render(text, vars)?,
        Value::Array(items) => {
            for item in items {
                fill(item, vars)?;
            }
        }
        Value::Object(items) => {
            for item in items.values_mut() {
                fill(item, vars)?;
            }
        }
        _ => (),
    }
    Ok(())
}

impl Webhook {
    pub fn request(&self, vars: &Variables) -> Result<(HttpRequest, Vec<u8>), PluginFault> {
        if !matches!(self.method.as_str(), "POST" | "GET") {
            return Err(invalid("Webhook 仅支持 GET 和 POST"));
        }
        let bad_url = || invalid("请填写有效的 HTTP 或 HTTPS 地址，变量仅用于路径和查询参数");
        let (_, rest) = self.url.split_once("://").ok_or_else(bad_url)?;
        let authority = rest.split(['/', '?']).next().unwrap_or_default();
        if authority.contains(['{', '@', '\\']) || self.url.contains('#') {
            return Err(bad_url());
        }
        let encoded = vars.iter().map(|(&k, v)| (k, encode(v))).collect();
        let mut url = render(&self.url, &encoded)?;
        if !self.query.is_empty() {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(&pairs(&self.query, vars)?);
        }
        let uri = url.parse::<http::Uri>().map_err(|_| bad_url())?;
        if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.host().is_none() {
            return Err(bad_url());
        }
        let (body, mime) = match self.format.as_str() {
            "json" if !self.body.is_empty() => {
                let mut value: Value = serde_json::from_str(&self.body)
                    .map_err(|_| invalid("请求体需要有效 JSON，变量请放在字符串中"))?;
                fill(&mut value, vars)?;
                (value.to_string(), "application/json")
            }
            "form" if !self.body.is_empty() => {
                let fields = serde_json::from_str(&self.body)
                    .map_err(|_| invalid("表单请填写 JSON 字符串键值对"))?;
                (pairs(&fields, vars)?, "application/x-www-form-urlencoded")
            }
            "text" | "json" | "form" => (render(&self.body, vars)?, "text/plain; charset=utf-8"),
            _ => return Err(invalid("未知请求体格式")),
        };
        let mut headers = Vec::new();
        for (name, template) in &self.headers {
            let key = name
                .parse::<http::HeaderName>()
                .map_err(|_| invalid("Webhook 请求头名称无效"))?;
            if matches!(
                key.as_str(),
                "host" | "content-length" | "transfer-encoding" | "connection"
            ) {
                return Err(invalid("请交由宿主设置连接和长度请求头"));
            }
            let value = render(template, vars)?;
            http::HeaderValue::from_bytes(value.as_bytes())
                .map_err(|_| invalid("请求头内容无效，请检查换行符"))?;
            headers.push((key.to_string(), value.into_bytes()));
        }
        if !body.is_empty() && !headers.iter().any(|(name, _)| name == "content-type") {
            headers.push(("content-type".into(), mime.as_bytes().to_vec()));
        }
        Ok((
            HttpRequest {
                method: self.method.clone(),
                url,
                headers,
            },
            body.into_bytes(),
        ))
    }
}
