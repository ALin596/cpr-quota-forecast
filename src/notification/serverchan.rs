//! Server 酱 Max 使用 SendKey 自带的数字 UID 选择专属子域名
use super::template::Variables;
use crate::host::invalid;
use gateway_plugin_sdk::{PluginFault, call::host::HttpRequest};
use serde_json::json;

pub fn request(key: &str, vars: &Variables) -> Result<(HttpRequest, Vec<u8>), PluginFault> {
    let (uid, _) = key
        .strip_prefix("scx-")
        .and_then(|s| s.split_once('-'))
        .filter(|(uid, token)| {
            !uid.is_empty()
                && uid.bytes().all(|c| c.is_ascii_digit())
                && token.len() == 24
                && token.bytes().all(|c| c.is_ascii_alphanumeric())
        })
        .ok_or_else(|| invalid("请填写有效的 Server 酱 Max SendKey"))?;
    let request = HttpRequest {
        method: "POST".into(),
        url: format!("https://{uid}.max.ft07.com/v1/send"),
        headers: vec![
            ("authorization".into(), format!("Bearer {key}").into_bytes()),
            ("content-type".into(), b"application/json".to_vec()),
        ],
    };
    let text = &vars["content"];
    let body = json!({
        "title": vars["title"].chars().take(100).collect::<String>(),
        "desp": &text[..text.floor_char_boundary(32 * 1024)],
        "short": text.chars().take(200).collect::<String>(),
        "tags": ["CPR", "账号监控"]
    });
    Ok((request, body.to_string().into_bytes()))
}
