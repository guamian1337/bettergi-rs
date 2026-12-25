//! 外部消息推送服务，兼容 C# `Service/Notifier/*` 的 12 种 HTTP 推送协议。

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use bgi_control::{LogLevel, LogPublisher, NotificationConfig};
use serde_json::json;

use crate::http_client::{hmac_sha256_base64, send_request, url_encode};

#[derive(Debug, Clone)]
pub struct NotificationPayload {
    pub event: String,
    pub result: String,
    pub message: String,
    pub timestamp: String,
}

impl NotificationPayload {
    pub fn new(
        event: impl Into<String>,
        result: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            event: event.into(),
            result: result.into(),
            message: message.into(),
            timestamp: format_local_timestamp(),
        }
    }
}

fn format_local_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let local_secs = secs + 8 * 3600;
    let days = (local_secs / 86400) as i64;
    let sod = local_secs % 86400;
    let h = sod / 3600;
    let m = (sod % 3600) / 60;
    let s = sod % 60;
    let (y, mo, d) = civil_from_days(days);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

pub fn notify_async(
    cfg: NotificationConfig,
    log_pub: LogPublisher,
    payload: NotificationPayload,
) {
    if !has_any_enabled(&cfg) {
        return;
    }
    tokio::task::spawn_blocking(move || {
        let results = dispatch_to_all(&cfg, &payload, "all");
        for (channel, res) in results {
            match res {
                Ok(()) => log_pub.emit(
                    LogLevel::Info,
                    "Notification",
                    format!("[{channel}] 通知发送成功: {}", payload.event),
                ),
                Err(err) => log_pub.emit(
                    LogLevel::Warn,
                    "Notification",
                    format!("[{channel}] 通知发送失败: {err}"),
                ),
            }
        }
    });
}

pub async fn send_test(
    cfg: NotificationConfig,
    channel: String,
) -> Result<String, String> {
    let payload = NotificationPayload::new(
        "TestNotification",
        "Success",
        "这是一条来自 BetterGI Rust 的测试推送消息。",
    );
    tokio::task::spawn_blocking(move || {
        let results = dispatch_to_all(&cfg, &payload, &channel);
        if results.is_empty() {
            return Err("当前未启用任何外部通知渠道".to_string());
        }
        let mut ok_names = Vec::new();
        let mut errs = Vec::new();
        for (name, res) in results {
            match res {
                Ok(()) => ok_names.push(name),
                Err(e) => errs.push(format!("{name}: {e}")),
            }
        }
        if errs.is_empty() {
            Ok(format!("测试推送已发送（{}）", ok_names.join(" / ")))
        } else if ok_names.is_empty() {
            Err(errs.join("；"))
        } else {
            Err(format!(
                "部分失败 — 成功: {}；失败: {}",
                ok_names.join("/"),
                errs.join("；")
            ))
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

pub fn has_any_enabled(cfg: &NotificationConfig) -> bool {
    cfg.webhook_enabled
        || cfg.discord_enabled
        || cfg.telegram_enabled
        || cfg.feishu_enabled
        || cfg.workweixin_enabled
        || cfg.dingding_enabled
        || cfg.serverchan_enabled
        || cfg.bark_enabled
        || cfg.onebot_enabled
        || cfg.gotify_enabled
        || cfg.meow_enabled
        || cfg.xxtui_enabled
}

fn want_channel(filter: &str, name: &str, enabled: bool) -> bool {
    if filter.eq_ignore_ascii_case("all") {
        enabled
    } else {
        filter.eq_ignore_ascii_case(name)
    }
}

fn dispatch_to_all(
    cfg: &NotificationConfig,
    payload: &NotificationPayload,
    filter: &str,
) -> Vec<(&'static str, Result<(), String>)> {
    let mut out = Vec::new();
    if want_channel(filter, "Webhook", cfg.webhook_enabled) {
        out.push(("Webhook", send_webhook(cfg, payload)));
    }
    if want_channel(filter, "Discord", cfg.discord_enabled) {
        out.push(("Discord", send_discord(cfg, payload)));
    }
    if want_channel(filter, "Telegram", cfg.telegram_enabled) {
        out.push(("Telegram", send_telegram(cfg, payload)));
    }
    if want_channel(filter, "Feishu", cfg.feishu_enabled) {
        out.push(("Feishu", send_feishu(cfg, payload)));
    }
    if want_channel(filter, "WorkWeixin", cfg.workweixin_enabled) {
        out.push(("WorkWeixin", send_workweixin(cfg, payload)));
    }
    if want_channel(filter, "DingDing", cfg.dingding_enabled) {
        out.push(("DingDing", send_dingding(cfg, payload)));
    }
    if want_channel(filter, "ServerChan", cfg.serverchan_enabled) {
        out.push(("ServerChan", send_serverchan(cfg, payload)));
    }
    if want_channel(filter, "Bark", cfg.bark_enabled) {
        out.push(("Bark", send_bark(cfg, payload)));
    }
    if want_channel(filter, "OneBot", cfg.onebot_enabled) {
        out.push(("OneBot", send_onebot(cfg, payload)));
    }
    if want_channel(filter, "Gotify", cfg.gotify_enabled) {
        out.push(("Gotify", send_gotify(cfg, payload)));
    }
    if want_channel(filter, "MeoW", cfg.meow_enabled) {
        out.push(("MeoW", send_meow(cfg, payload)));
    }
    if want_channel(filter, "xxtui", cfg.xxtui_enabled) {
        out.push(("xxtui", send_xxtui(cfg, payload)));
    }
    out
}

fn post_json(url: &str, headers: &BTreeMap<String, String>, body: serde_json::Value) -> Result<(), String> {
    let json_text = body.to_string();
    let resp = send_request("POST", url, Some(&json_text), headers, 15_000)?;
    if resp.is_success() {
        Ok(())
    } else {
        Err(format!("HTTP {} — {}", resp.status_code, resp.body.chars().take(180).collect::<String>()))
    }
}

fn send_webhook(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let url = cfg.webhook_endpoint.trim();
    if url.is_empty() {
        return Err("Webhook 地址为空".into());
    }
    post_json(
        url,
        &BTreeMap::new(),
        json!({
            "send_to": cfg.webhook_send_to,
            "event": p.event,
            "result": p.result,
            "timestamp": p.timestamp,
            "screenshot": serde_json::Value::Null,
            "message": p.message,
            "data": serde_json::Value::Null,
        }),
    )
}

fn send_discord(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let url = cfg.discord_webhook_url.trim();
    if url.is_empty() {
        return Err("Discord Webhook 地址为空".into());
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    let target = format!("{url}{sep}with_components=true");
    let mut body = serde_json::Map::new();
    body.insert("flags".into(), json!(1 << 15));
    if !cfg.discord_username.trim().is_empty() {
        body.insert("username".into(), json!(cfg.discord_username.trim()));
    }
    body.insert(
        "components".into(),
        json!([{
            "type": 17,
            "components": [
                { "type": 10, "content": p.message },
                { "type": 10, "content": format!("-# {} | {}\n-# {}", p.event, p.result, p.timestamp) }
            ]
        }]),
    );
    post_json(&target, &BTreeMap::new(), serde_json::Value::Object(body))
}

fn send_telegram(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let token = cfg.telegram_bot_token.trim();
    let chat_id = cfg.telegram_chat_id.trim();
    if token.is_empty() || chat_id.is_empty() {
        return Err("Telegram Bot Token 或 Chat ID 为空".into());
    }
    let base = if cfg.telegram_api_base_url.trim().is_empty() {
        "https://api.telegram.org/bot".to_string()
    } else {
        let mut s = cfg.telegram_api_base_url.trim().trim_end_matches('/').to_string();
        if !s.starts_with("http://") && !s.starts_with("https://") {
            s = format!("https://{s}");
        }
        if !s.ends_with("/bot") {
            s.push_str("/bot");
        }
        s
    };
    let url = format!("{base}{token}/sendMessage");
    post_json(
        &url,
        &BTreeMap::new(),
        json!({
            "chat_id": chat_id,
            "text": format!("[BetterGI · {}] {}\n{}", p.event, p.timestamp, p.message),
        }),
    )
}

fn send_feishu(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let url = cfg.feishu_webhook_url.trim();
    if url.is_empty() {
        return Err("飞书 Webhook 地址为空".into());
    }
    let template = match p.result.as_str() {
        "Error" | "Failed" => "red",
        _ => "blue",
    };
    post_json(
        url,
        &BTreeMap::new(),
        json!({
            "msg_type": "interactive",
            "card": {
                "schema": "2.0",
                "config": { "width_mode": "compact" },
                "header": {
                    "template": template,
                    "title": { "tag": "plain_text", "content": format!("BetterGI · {}", p.event) }
                },
                "body": {
                    "elements": [{
                        "tag": "markdown",
                        "content": format!("**时间**：{}\n**状态**：{}\n\n{}", p.timestamp, p.result, p.message)
                    }]
                }
            }
        }),
    )
}

fn send_workweixin(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let url = cfg.workweixin_webhook_url.trim();
    if url.is_empty() {
        return Err("企业微信 Webhook 地址为空".into());
    }
    post_json(
        url,
        &BTreeMap::new(),
        json!({
            "msgtype": "text",
            "text": {
                "content": format!("{}\n\n{}", p.timestamp, p.message)
            }
        }),
    )
}

fn send_dingding(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let raw_url = cfg.dingding_webhook_url.trim();
    if raw_url.is_empty() {
        return Err("钉钉 Webhook 地址为空".into());
    }
    let url = if cfg.dingding_secret.trim().is_empty() {
        raw_url.to_string()
    } else {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let to_sign = format!("{ts}\n{}", cfg.dingding_secret.trim());
        let sign = hmac_sha256_base64(cfg.dingding_secret.trim(), &to_sign);
        let sep = if raw_url.contains('?') { '&' } else { '?' };
        format!("{raw_url}{sep}timestamp={ts}&sign={}", url_encode(&sign))
    };
    post_json(
        &url,
        &BTreeMap::new(),
        json!({
            "msgtype": "text",
            "text": { "content": format!("[{}] {}", p.event, p.message) },
            "at": { "atUserIds": [], "isAtAll": false }
        }),
    )
}

fn send_serverchan(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let key = cfg.serverchan_send_key.trim();
    if key.is_empty() {
        return Err("ServerChan SendKey 为空".into());
    }
    let url = if let Some(rest) = key.strip_prefix("sctp")
        && let Some((num, _)) = rest.split_once('t')
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit())
    {
        format!("https://{num}.push.ft07.com/send/{key}.send")
    } else {
        format!("https://sctapi.ftqq.com/{key}.send")
    };
    let form = format!(
        "title={}&desp={}",
        url_encode("BetterGI·更好的原神"),
        url_encode(&format!("**时间**: {}\n\n**消息**: {}", p.timestamp, p.message))
    );
    let mut headers = BTreeMap::new();
    headers.insert(
        "Content-Type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    );
    let resp = send_request("POST", &url, Some(&form), &headers, 15_000)?;
    if resp.is_success() {
        Ok(())
    } else {
        Err(format!("ServerChan HTTP {}", resp.status_code))
    }
}

fn send_bark(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let keys: Vec<&str> = cfg
        .bark_device_keys
        .split([',', ';', ' ', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if keys.is_empty() {
        return Err("Bark DeviceKey 为空".into());
    }
    let base = if cfg.bark_api_endpoint.trim().is_empty() {
        "https://api.day.app"
    } else {
        cfg.bark_api_endpoint.trim().trim_end_matches('/')
    };
    let url = format!("{base}/push");
    post_json(
        &url,
        &BTreeMap::new(),
        json!({
            "title": format!("BetterGI · {}", p.event),
            "body": format!("{}\n{}", p.timestamp, p.message),
            "device_keys": keys,
            "group": if cfg.bark_group.trim().is_empty() { "default" } else { cfg.bark_group.trim() },
            "sound": if cfg.bark_sound.trim().is_empty() { "minuet" } else { cfg.bark_sound.trim() },
        }),
    )
}

fn send_onebot(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let endpoint = cfg.onebot_endpoint.trim().trim_end_matches('/');
    if endpoint.is_empty() {
        return Err("OneBot 地址为空".into());
    }
    let user_id = cfg.onebot_user_id.trim();
    let group_id = cfg.onebot_group_id.trim();
    if user_id.is_empty() && group_id.is_empty() {
        return Err("OneBot 需要至少填写 UserId 或 GroupId".into());
    }
    let url = if endpoint.ends_with("/send_msg") {
        endpoint.to_string()
    } else {
        format!("{endpoint}/send_msg")
    };
    let mut headers = BTreeMap::new();
    if !cfg.onebot_token.trim().is_empty() {
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", cfg.onebot_token.trim()),
        );
    }
    let text = format!("[BetterGI · {}]\n{}\n{}", p.event, p.timestamp, p.message);
    if !user_id.is_empty() {
        post_json(
            &url,
            &headers,
            json!({
                "message_type": "private",
                "user_id": user_id,
                "message": text,
            }),
        )?;
    }
    if !group_id.is_empty() {
        post_json(
            &url,
            &headers,
            json!({
                "message_type": "group",
                "group_id": group_id,
                "message": text,
            }),
        )?;
    }
    Ok(())
}

fn send_gotify(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let base = cfg.gotify_url.trim().trim_end_matches('/');
    let token = cfg.gotify_app_token.trim();
    if base.is_empty() || token.is_empty() {
        return Err("Gotify 服务地址或 App Token 为空".into());
    }
    let mut headers = BTreeMap::new();
    headers.insert("X-Gotify-Key".to_string(), token.to_string());
    post_json(
        &format!("{base}/message"),
        &headers,
        json!({
            "title": "BetterGI·更好的原神",
            "message": format!("时间: {}\n\n消息: {}", p.timestamp, p.message),
            "priority": cfg.gotify_priority.max(0),
        }),
    )
}

fn send_meow(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let nick = cfg.meow_nickname.trim();
    if nick.is_empty() {
        return Err("MeoW 昵称为空".into());
    }
    let mut url = format!("https://api.chuckfang.com/{}", url_encode(nick));
    if !cfg.meow_title.trim().is_empty() {
        url.push('/');
        url.push_str(&url_encode(cfg.meow_title.trim()));
    }
    post_json(
        &url,
        &BTreeMap::new(),
        json!({
            "title": "BetterGI·更好的原神",
            "msg": format!("时间: {}\n\n事件消息: {}", p.timestamp, p.message),
        }),
    )
}

fn send_xxtui(cfg: &NotificationConfig, p: &NotificationPayload) -> Result<(), String> {
    let key = cfg.xxtui_api_key.trim();
    if key.is_empty() {
        return Err("xxtui API Key 为空".into());
    }
    let channels: Vec<&str> = cfg
        .xxtui_channels
        .split([',', ';', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let channels_json = if channels.is_empty() {
        vec!["WX_MP"]
    } else {
        channels
    };
    let from = if cfg.xxtui_from.trim().is_empty() {
        "Better原神"
    } else {
        cfg.xxtui_from.trim()
    };
    post_json(
        &format!("https://www.xxtui.com/xxtui/{key}"),
        &BTreeMap::new(),
        json!({
            "from": from,
            "title": format!("BetterGI · {}", p.event),
            "content": format!("{}\n{}", p.timestamp, p.message),
            "channels": channels_json,
        }),
    )
}
