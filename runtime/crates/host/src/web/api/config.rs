//! GET/PUT /api/config：配置中心（08 §2.2）——llm / tools / agent 热通道 + mcp_servers
//! 持久通道（W17 迭代七自 api.rs 按域拆出，纯搬家零逻辑改动）。
//! agent 段 env 热应用（P5/E1，agent-loop InProcess 本进程自读，下轮对话即生效）；
//! 全成才 merge 落盘 config.json，任一失败 → 字段级 400 且不落盘（重启即回滚）。
use super::super::{bad_request, dispatch_or_err, json_resp};
use crate::config;
use agent_kernel_kernel::Kernel;
use serde_json::{json, Value};
use tokio::net::TcpStream;

/// agent 段数值键（P5/E1）：非法值（非数字）直接 400，防垃圾配置静默失效。
const AGENT_NUMERIC_KEYS: &[&str] = &[
    "max_rounds",
    "history_limit",
    "compact_trigger",
    "compact_keep",
    "ctx_budget_tokens",
    "compact_summary_tokens",
    "read_only_nudge_after",
    "read_only_stop_after",
    "turn_round_limit",
    "tool_result_limit",
    "tool_offload_chars",
    "text_attach_limit",
    "max_call_depth",
    "ctx_handoff_limit",
    "max_inflight",
    "max_total_inflight",
    "budget_secs",
    "token_budget",
    // A2：credits 成本闸（当日额度，可为小数）。
    "budget_credits",
    "retry_attempts",
    "retry_base_ms",
    "llm_context_tokens",
    "no_progress_repeat_limit",
];

/// agent 段设置热应用（P5/E1）：逐键 set env（agent-loop InProcess 在本进程自读，
/// 下轮对话即生效；MAX_ROUNDS 每轮读取，同样热生效）。返回应用的键数。
///
/// P1 起数组型键（`skills_allow` / `tools_allow`）也在此处理：它们**不能**走
/// `AGENT_ENV_MAP` 的标量通道（数组会被 `to_string()` 变成 `["a","b"]` 文本），
/// 故单独走 [`config::agent_list_env_value`] —— 与启动时持久通道同一归一化函数。
fn apply_agent_to_env(agent: &Value) -> Result<usize, String> {
    let Some(obj) = agent.as_object() else {
        return Err("agent 需为对象".into());
    };
    let mut n = 0;
    // 双模式（0.3.0）：mode 先处理——与当前模式不同则把预设写进 env（PROMPT / AGENT_TOOLS_ALLOW /
    // BASH_COMMAND_ALLOW，solo 会清掉 PROMPT 与 bash 白名单）。随后循环里显式给的字段可覆盖预设。
    if let Some(v) = obj.get("mode") {
        if !v.is_null() {
            let Some(s) = v.as_str() else {
                return Err("agent.mode 需为字符串（solo / dispatch）".into());
            };
            let Some(target) = config::normalize_mode(s) else {
                return Err(format!("agent.mode 非法: {s}（可选 solo / dispatch）"));
            };
            let cur = std::env::var("AGENT_MODE").unwrap_or_default();
            if !cur.eq_ignore_ascii_case(target) {
                config::apply_mode_env(target)?;
            } else {
                std::env::set_var("AGENT_MODE", target);
            }
            n += 1;
        }
    }
    for (k, v) in obj {
        if k == "mode" {
            continue;
        }
        // 数组型键先处理。null = 「不修改」（与下面落盘 merge 的 `if !v.is_null()` 同一条
        // 规则）：若此处把 null 当「清除 env」而落盘却保留旧值，就会出现「面板提交后收窄
        // 解除、重启后又回来」的分裂状态——比任一单一语义都糟。真正想清空就提交 `[]`
        // （= 一个都不挂，落哨兵），想回到「不设限」请编辑 config.json 删掉该键。
        if let Some((_, env)) = config::AGENT_LIST_ENV_MAP.iter().find(|(k2, _)| k2 == k) {
            if v.is_null() {
                continue;
            }
            let Some(s) = config::agent_list_env_value(v) else {
                // 非数组非 null：报错而不是静默忽略——面板提交错类型时，「设置了没反应」
                // 比一句 400 难查得多。
                return Err(format!("{k} 需为字符串数组"));
            };
            std::env::set_var(env, s);
            n += 1;
            continue;
        }
        if v.is_null() {
            continue;
        }
        if k == "agent_preset" {
            let ok = v.as_str().map(|s| matches!(s, "standard" | "ptc" | "minimal" | "chat" | "plan")).unwrap_or(false);
            if !ok {
                return Err("agent.agent_preset 需为 standard / ptc / minimal / chat / plan".into());
            }
        }
        if k == "tool_presentation" {
            let ok = v.as_str().map(|s| matches!(s, "native" | "ptc" | "both")).unwrap_or(false);
            if !ok {
                return Err("agent.tool_presentation 需为 native / ptc / both".into());
            }
        }
        if AGENT_NUMERIC_KEYS.contains(&k.as_str()) {
            let ok = v.is_number() || v.as_str().map(|s| s.trim().parse::<f64>().is_ok()).unwrap_or(false);
            if !ok {
                return Err(format!("{k} 需为数字"));
            }
        }
        let Some((_, env)) = config::AGENT_ENV_MAP.iter().find(|(k2, _)| k2 == k) else {
            continue; // 未知键忽略（前向兼容），不落 env
        };
        let s = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        std::env::set_var(env, s);
        n += 1;
    }
    Ok(n)
}

/// agent 段回显视图（P5/E1）：env 当前值（含缺省语义）。system_prompt 在面板编辑；
/// `prompt`（PROMPT 具名模板）**只回显不编辑**：面板没有对应字段，但「随包发的调度人格
/// 到底生效了没」只能从这里看出来——装完查 `/api/config` 是唯一的验收手段。
fn agent_config_view() -> Value {
    fn env_num(k: &str, d: i64) -> i64 {
        std::env::var(k).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(d)
    }
    // 名单回显：env 缺失 → null（= 未配置 = 不设限）；哨兵 `"-"` → []（= 一个都不挂）。
    // 这两种状态在面板上必须长得不一样，否则用户看不出「我把技能全关了」和「我什么都没配」。
    fn env_list(k: &str) -> Value {
        match std::env::var(k) {
            Err(_) => Value::Null,
            Ok(v) if v.trim() == crate::agent_identity::EMPTY_SENTINEL => json!([]),
            Ok(v) => json!(v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()),
        }
    }
    json!({
        "max_rounds": env_num("MAX_ROUNDS", 8),
        "system_prompt": std::env::var("AGENT_SYSTEM_PROMPT").unwrap_or_default(),
        "history_limit": env_num("HISTORY_LIMIT", 0),
        "compact_trigger": env_num("COMPACT_TRIGGER", 0),
        "compact_keep": env_num("COMPACT_KEEP", 10),
        "ctx_budget_tokens": env_num("CTX_BUDGET_TOKENS", 98304),
        "compact_summary_tokens": env_num("COMPACT_SUMMARY_TOKENS", 1500),
        "read_only_nudge_after": env_num("READ_ONLY_NUDGE_AFTER", 30),
        "read_only_stop_after": env_num("READ_ONLY_STOP_AFTER", 120),
        "turn_round_limit": env_num("TURN_ROUND_LIMIT", 150),
        "tool_result_limit": env_num("TOOL_RESULT_LIMIT", 8000),
        "tool_offload_chars": env_num("TOOL_OFFLOAD_CHARS", 8000),
        "text_attach_limit": env_num("TEXT_ATTACH_LIMIT", 24000),
        "max_call_depth": env_num("AGENT_MAX_CALL_DEPTH", 2),
        "ctx_handoff_limit": env_num("CTX_HANDOFF_LIMIT", 3),
        "max_inflight": env_num("AGENT_MAX_INFLIGHT", 8),
        "max_total_inflight": env_num("AGENT_MAX_TOTAL_INFLIGHT", 32),
        "budget_secs": env_num("CHAT_BUDGET_SECS", 0),
        "token_budget": env_num("CHAT_TOKEN_BUDGET", 0),
        // A2：credits 成本闸（当日额度，可为小数；0 = 禁用）。
        "budget_credits": std::env::var("CHAT_CREDIT_BUDGET")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .unwrap_or(0.0),
        // 与 agent-loop 默认一致（retry_attempts=1）。
        "retry_attempts": env_num("LLM_RETRY_ATTEMPTS", 1),
        "retry_base_ms": env_num("LLM_RETRY_BASE_MS", 500),
        "llm_context_tokens": env_num("LLM_CONTEXT_TOKENS", 0),
        "no_progress_repeat_limit": env_num("NO_PROGRESS_REPEAT_LIMIT", 4),
        // 多专业 agent（P1）：人格与能力收窄视图。空字符串 → null，语义与名单一致。
        // 工作模式（0.3.0）：dispatch = 调度台 + 任务 agent；solo = 单 agent 直接干活。
        // env 未设时按当前 PROMPT / tools_allow 是否带调度特征推断，保证回显与行为一致。
        "mode": std::env::var("AGENT_MODE").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
            let prompt_dispatch = std::env::var("PROMPT").map(|p| p.trim() == config::DISPATCH_PROMPT).unwrap_or(false);
            let has_dispatch = std::env::var("AGENT_TOOLS_ALLOW")
                .map(|v| v.split(',').any(|s| s.trim() == "dispatch_agent"))
                .unwrap_or(false);
            if prompt_dispatch || has_dispatch { config::MODE_DISPATCH } else { config::MODE_SOLO }.to_string()
        }),
        "role": std::env::var("AGENT_ROLE").ok().filter(|s| !s.trim().is_empty()),
        "system_prompt_file": std::env::var("AGENT_SYSTEM_PROMPT_FILE").ok().filter(|s| !s.trim().is_empty()),
        // 具名模板名（assets prompts 的首行 `# name`），不是文件路径也不是正文。
        "prompt": std::env::var("PROMPT").ok().filter(|s| !s.trim().is_empty()),
        "appendix": std::env::var("AGENT_SKILLS_APPENDIX").ok().filter(|s| !s.trim().is_empty()),
        "skills_allow": env_list("AGENT_SKILLS_ALLOW"),
        "tools_allow": env_list("AGENT_TOOLS_ALLOW"),
        "agent_preset": std::env::var("AGENT_PRESET").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "standard".into()),
        "tool_presentation": std::env::var("AGENT_TOOL_PRESENTATION").ok().filter(|s| !s.trim().is_empty()),
    })
}

/// media 段单组回显（tools PLAN §九）：字段透传（config.json > env 缺省），key 掩码同
/// llm.key 规则——只回 key_set + 尾 4 位，绝不回明文。
fn media_section_view(sec: Option<&Value>, fields: &[(&str, &str)]) -> Value {
    let mut out = serde_json::Map::new();
    for (field, env) in fields {
        let v = sec
            .and_then(|s| s.get(*field))
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var(*env).ok())
            .unwrap_or_default();
        if *field == "key" {
            out.insert("key".into(), key_view(&v));
        } else {
            out.insert((*field).into(), json!(v));
        }
    }
    // W19 站点默认参数：extra 为对象，不走字符串字段透传——原样回显（无掩码需求）
    if let Some(extra) = sec.and_then(|s| s.get("extra")).filter(|v| v.is_object()) {
        out.insert("extra".into(), extra.clone());
    }
    Value::Object(out)
}

/// key 掩码视图（与 llm.key / mcp env 键同规则）。
fn key_view(v: &str) -> Value {
    if v.is_empty() {
        json!({"key_set": false})
    } else {
        let tail: String = v.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
        json!({"key_set": true, "key_tail": tail})
    }
}

/// media 段校验（PLAN §九，宽松）：image 组 base_url/model/key；video 组 base_url/model/
/// key/submit_url/query_url。规则：值须为字符串；base_url 非空须 http(s):// 开头；
/// submit_url/query_url 非空须 http(s):// 或 / 开头（相对路径以 base_url 为基由脚本拼接）；
/// video.extra（W19 站点默认参数）须为对象。未知键忽略（前向兼容）。合法返回 Ok(())，
/// 否则 Err(可读信息)。
fn validate_media(media: &Value) -> Result<(), String> {
    let url_ok = |s: &str, allow_relative: bool| {
        s.starts_with("http://") || s.starts_with("https://") || (allow_relative && s.starts_with('/'))
    };
    for (group, fields) in [
        ("image", vec![("base_url", false), ("model", false), ("key", false)]),
        ("video", vec![("base_url", false), ("model", false), ("key", false), ("submit_url", true), ("query_url", true)]),
    ] {
        let Some(sec) = media.get(group).filter(|v| v.is_object()) else {
            continue; // 组不传 = 不修改该组
        };
        for (field, allow_relative) in fields {
            if let Some(v) = sec.get(field) {
                if v.is_null() {
                    continue;
                }
                let Some(s) = v.as_str() else {
                    return Err(format!("media.{group}.{field} 需为字符串"));
                };
                let s = s.trim();
                if s.is_empty() {
                    continue; // 空串 = 不修改（与 llm key 留空同规则）
                }
                if (field == "base_url" || field == "submit_url" || field == "query_url")
                    && !url_ok(s, allow_relative)
                {
                    let shape = if allow_relative { "http(s):// 或 / 开头的路径" } else { "http(s):// 开头" };
                    return Err(format!("media.{group}.{field} 形态非法（需{shape}）: {s}"));
                }
            }
        }
        // W19 站点默认参数（仅 video 组有消费方）：extra 须为对象；image 组暂无消费方，
        // extra 作为未知键忽略（前向兼容，见 media_section_validates_urls_and_types 探针）
        if group == "video" {
            if let Some(extra) = sec.get("extra").filter(|v| !v.is_null()) {
                if !extra.is_object() {
                    return Err("media.video.extra 需为对象（站点默认参数 JSON，如 {\"mode\":\"text\",\"size\":\"720P\"}）".to_string());
                }
            }
        }
    }
    Ok(())
}

/// media 段回显视图（GET /api/config）：image（生图）/ video（生视频）两组。
fn media_config_view(cfg: &Value) -> Value {
    let media = cfg.get("media");
    json!({
        "image": media_section_view(
            media.and_then(|m| m.get("image")),
            &[("base_url", "MEDIA_IMAGE_BASE_URL"), ("model", "MEDIA_IMAGE_MODEL"), ("key", "MEDIA_IMAGE_KEY")],
        ),
        "video": media_section_view(
            media.and_then(|m| m.get("video")),
            &[
                ("base_url", "MEDIA_VIDEO_BASE_URL"),
                ("model", "MEDIA_VIDEO_MODEL"),
                ("key", "MEDIA_VIDEO_KEY"),
                ("submit_url", "MEDIA_VIDEO_SUBMIT_URL"),
                ("query_url", "MEDIA_VIDEO_QUERY_URL"),
            ],
        ),
    })
}

/// voice 段回显视图（GET /api/config）：语音陪练（ASR/TTS）选本地还是云端。
/// 字段与 config.json `voice` 段一一对应；cloud_api_key 只回 key_set + 尾 4 位。
fn voice_config_view(cfg: &Value) -> Value {
    let sec = cfg.get("voice");
    let mut out = serde_json::Map::new();
    for (field, env) in [
        ("asr_engine", "VOICE_ASR_ENGINE"),
        ("tts_engine", "VOICE_TTS_ENGINE"),
        ("asr_model", "VOICE_ASR_MODEL"),
        ("tts_voice", "VOICE_TTS_VOICE"),
        ("cloud_base_url", "VOICE_CLOUD_BASE_URL"),
        ("cloud_api_key", "VOICE_CLOUD_API_KEY"),
        ("cloud_asr_model", "VOICE_CLOUD_ASR_MODEL"),
        ("cloud_tts_model", "VOICE_CLOUD_TTS_MODEL"),
        ("cloud_voice", "VOICE_CLOUD_VOICE"),
    ] {
        let v = sec
            .and_then(|s| s.get(field))
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var(env).ok())
            .unwrap_or_default();
        if field == "cloud_api_key" {
            // 敏感字段与 llm.key 同规则：只回 key_set + 尾 4 位，绝不回明文。
            out.insert(field.into(), key_view(&v));
        } else {
            out.insert(field.into(), json!(v));
        }
    }
    Value::Object(out)
}

/// net 段回显视图（GET /api/config）：代理 / 镜像 / 超时。
/// 缺省一律回 `net::net_defaults()` 的形态（`proxy: "auto"` 等），前端不必判空。
fn net_config_view(cfg: &Value) -> Value {
    let def = crate::net::net_defaults();
    let sec = cfg.get("net");
    let pick = |field: &str| -> Value {
        sec.and_then(|s| s.get(field))
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| def.get(field).cloned().unwrap_or(Value::Null))
    };
    let proxy = pick("proxy");
    // proxy 模式归一：auto/off 或一条手填 URL；回给前端 `proxy_mode` 便于选择器直接选中。
    let mode = match proxy.as_str().map(str::trim).unwrap_or("auto") {
        "" | "auto" => "auto",
        "off" | "none" | "disabled" | "0" | "false" => "off",
        _ => "manual",
    };
    json!({
        "proxy_mode": mode,
        "proxy": proxy,
        "no_proxy": pick("no_proxy"),
        "npm_registry": pick("npm_registry"),
        "timeout_secs": pick("timeout_secs"),
        // 生效值（当前进程环境里实际有代理没代理），「测试连接」与排障都用得上。
        "env_proxy_active": crate::net::proxy_env().into_iter().find(|(k, _)| k == "HTTPS_PROXY").is_some(),
    })
}

/// net 段校验：proxy 只能是 auto|off 或 http(s):// 地址；npm_registry 非空须 http(s)://；
/// timeout_secs 须为正整数。
fn validate_net(net: &Value) -> Result<(), String> {
    let Some(sec) = net.as_object() else { return Ok(()) };
    if let Some(v) = sec.get("proxy").and_then(Value::as_str) {
        let s = v.trim();
        let low = s.to_ascii_lowercase();
        let keyword = matches!(low.as_str(), "" | "auto" | "off" | "none" | "disabled");
        if !keyword && !s.starts_with("http://") && !s.starts_with("https://") && !s.starts_with("socks5://") {
            return Err("net.proxy 只能是 auto | off 或 http:// / https:// / socks5:// 地址".to_string());
        }
    }
    if let Some(v) = sec.get("npm_registry").and_then(Value::as_str) {
        let s = v.trim();
        if !s.is_empty() && !s.starts_with("http://") && !s.starts_with("https://") {
            return Err("net.npm_registry 需以 http:// 或 https:// 开头".to_string());
        }
    }
    if let Some(v) = sec.get("timeout_secs") {
        let ok = v.as_u64().map(|n| n >= 1).unwrap_or_else(|| {
            v.as_str().map(|s| s.trim().parse::<u64>().map(|n| n >= 1).unwrap_or(false)).unwrap_or(false)
        });
        if !ok && !v.is_null() {
            return Err("net.timeout_secs 需为 ≥1 的整数（秒）".to_string());
        }
    }
    Ok(())
}

/// voice 段校验：引擎只能 auto|local|cloud；cloud_base_url 非空须 http(s)://。
fn validate_voice(voice: &Value) -> Result<(), String> {
    let Some(sec) = voice.as_object() else { return Ok(()) };
    for key in ["asr_engine", "tts_engine"] {
        if let Some(v) = sec.get(key).and_then(Value::as_str) {
            let s = v.trim().to_ascii_lowercase();
            if !s.is_empty() && !matches!(s.as_str(), "auto" | "local" | "cloud") {
                return Err(format!("voice.{key} 只能是 auto | local | cloud"));
            }
        }
    }
    if let Some(v) = sec.get("cloud_base_url").and_then(Value::as_str) {
        let s = v.trim();
        if !s.is_empty() && !s.starts_with("http://") && !s.starts_with("https://") {
            return Err("voice.cloud_base_url 需以 http:// 或 https:// 开头".to_string());
        }
    }
    Ok(())
}

/// external_channels 段回显视图：对每个通道段里的敏感字段
/// （client_secret/token/key/api_key/password）只回 key_set + key_tail，绝不回明文；
/// 非敏感字段原样回显。这是通用外部通道扩展点：宿主不绑定任何具体 IM 平台，
/// 通道段与字段名都由消费方定义。
fn external_channels_view(cfg: &Value) -> Value {
    let mut channels = cfg.get("external_channels")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    const SECRET_FIELDS: &[&str] = &["client_secret", "token", "key", "api_key", "password"];
    for section in channels.values_mut() {
        let Some(obj) = section.as_object_mut() else { continue; };
        for k in SECRET_FIELDS {
            if let Some(v) = obj.get(*k).and_then(Value::as_str) {
                let redacted = if v.is_empty() {
                    json!({"key_set": false})
                } else {
                    let tail: String = v.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
                    json!({"key_set": true, "key_tail": tail})
                };
                obj.insert((*k).to_string(), redacted);
            }
        }
    }
    json!(channels)
}

/// GET /api/config：llm 视图（config.json > env 缺省；key 只回 key_set + 尾 4 位，绝不回明文）
/// + tools 全集视图（list all=true，含未启用项，各项附 enabled）+ skills 计数。
pub(crate) async fn get_config(stream: &mut TcpStream, kernel: &Kernel) -> anyhow::Result<()> {
    let cfg = config::load_config();
    let llm = cfg.get("llm").cloned().unwrap_or_else(|| json!({}));
    let provider = llm
        .get("provider")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| std::env::var("LLM_PROVIDER").unwrap_or_else(|_| "mock".into()));
    let anthropic = provider == "anthropic";
    let model_default = match provider.as_str() {
        "openai" => "gpt-4o-mini",
        "anthropic" => "claude-3-5-sonnet-latest",
        "ollama" => "qwen2.5:7b",
        _ => "mock-1",
    };
    let model = llm
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| std::env::var("LLM_MODEL").unwrap_or_else(|_| model_default.into()));
    let (base_env, base_default, key_env) = if anthropic {
        ("ANTHROPIC_BASE_URL", "https://api.anthropic.com", "ANTHROPIC_API_KEY")
    } else {
        ("LLM_BASE_URL", "https://api.openai.com/v1", "OPENAI_API_KEY")
    };
    let base_url = llm
        .get("base_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| std::env::var(base_env).unwrap_or_else(|_| base_default.into()));
    let ollama_host = std::env::var("OLLAMA_HOST").unwrap_or_else(|_| "localhost:11434".into());
    let key = llm
        .get("api_key")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| std::env::var(key_env).ok())
        .unwrap_or_default();
    let key_view = if key.is_empty() {
        json!({"key_set": false})
    } else {
        let tail: String = key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
        json!({"key_set": true, "key_tail": tail})
    };

    // 工具三池聚合视图（前端按 pool 分组渲染）：内置（list all，mcp__ 前缀除外）+
    // 技能工具（skill_tools all）+ MCP（mcp_tools）；各项统一 {name,enabled,pool,...}。
    let mut tools: Vec<Value> = Vec::new();
    if let Ok(v) = dispatch_or_err(kernel, "tools", json!({"op": "list", "all": true})).await {
        if let Some(arr) = v.get("tools").and_then(Value::as_array) {
            for t in arr {
                let name = t.get("name").and_then(Value::as_str).unwrap_or("?");
                if name.starts_with("mcp__") {
                    continue; // MCP 工具走下方 mcp_tools 视图（pool/mcp_server 标注更完整）
                }
                tools.push(json!({
                    "name": name,
                    "enabled": t.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                    "pool": "builtin",
                    "description": t.get("description").cloned().unwrap_or(Value::Null),
                    "parameters": t.get("parameters").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }
    if let Ok(v) = dispatch_or_err(kernel, "tools", json!({"op": "skill_tools", "all": true})).await {
        if let Some(arr) = v.get("tools").and_then(Value::as_array) {
            for t in arr {
                tools.push(json!({
                    "name": t.get("name").and_then(Value::as_str).unwrap_or("?"),
                    "enabled": t.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                    "pool": "skill",
                    "skill": t.get("skill").cloned().unwrap_or(Value::Null),
                    "description": t.get("description").cloned().unwrap_or(Value::Null),
                    "parameters": t.get("parameters").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }
    // §八 MCP 区块：servers 状态（状态徽章数据源）；工具项并入上方聚合数组
    let mut mcp_servers: Value = json!([]);
    let mcp_decl = cfg.get("mcp_servers").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    if let Ok(v) = dispatch_or_err(kernel, "tools", json!({"op": "mcp_tools"})).await {
        mcp_servers = v.get("servers").cloned().unwrap_or_else(|| json!([]));
        if let Some(arr) = v.get("tools").and_then(Value::as_array) {
            for t in arr {
                tools.push(json!({
                    "name": t.get("name").and_then(Value::as_str).unwrap_or("?"),
                    "enabled": t.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                    "pool": "mcp",
                    "mcp_server": t.get("server").cloned().unwrap_or(Value::Null),
                    "description": t.get("description").cloned().unwrap_or(Value::Null),
                    "parameters": t.get("parameters").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }
    // config.json 声明的 mcp_servers（持久配置视图）：回显 command/cwd + env 各键的 key 状态
    // （key 只回 key_set + 尾 4 位，绝不回明文）。前端按此渲染 API key 输入框。
    let mcp_decl_view: Vec<Value> = mcp_decl
        .as_object()
        .map(|obj| {
            obj.iter()
                .map(|(name, spec)| {
                    let env = spec.get("env").and_then(Value::as_object).cloned().unwrap_or_default();
                    let env_view: Vec<Value> = env
                        .iter()
                        .map(|(k, v)| {
                            let s = v.as_str().unwrap_or("");
                            if s.is_empty() {
                                json!({"key": k, "key_set": false})
                            } else {
                                let tail: String = s.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
                                json!({"key": k, "key_set": true, "key_tail": tail})
                            }
                        })
                        .collect();
                    json!({
                        "name": name,
                        "command": spec.get("command").cloned().unwrap_or(Value::Null),
                        "cwd": spec.get("cwd").cloned().unwrap_or(Value::Null),
                        "env": env_view,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    // 状态合并：tools 回显的 servers 状态（ready/failed/...）与声明兜底（未启动前声明即所见）
    let mut mcp_decl_merge: Vec<Value> = mcp_decl_view;
    if let Ok(v) = dispatch_or_err(kernel, "tools", json!({"op": "mcp_tools"})).await {
        if let Some(arr) = v.get("servers").and_then(Value::as_array) {
            for (_i, decl) in mcp_decl_merge.iter_mut().enumerate() {
                let name = decl.get("name").and_then(Value::as_str).unwrap_or("");
                if let Some(st) = arr.iter().find(|s| s.get("name").and_then(Value::as_str) == Some(name)) {
                    decl["status"] = st.get("status").cloned().unwrap_or(Value::Null);
                    decl["tools"] = st.get("tools").cloned().unwrap_or(Value::Null);
                    if let Some(err) = st.get("error") {
                        decl["error"] = err.clone();
                    }
                }
            }
        }
    }
    let skills_count = match dispatch_or_err(kernel, "assets", json!({"op": "skills.list"})).await {
        Ok(v) => v.get("skills").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0),
        Err(_) => 0,
    };
    json_resp(
        stream,
        200,
        json!({
            "ok": true,
            "config": {
                "llm": {"provider": provider, "model": model, "base_url": base_url, "ollama_host": ollama_host, "key": key_view},
                "tools": tools,
                "tools_extra_dirs": extra_dirs_view(&cfg),
                "tools_auto_grant": std::env::var("WORKSPACE_AUTO_GRANT").map(|v| v != "0").unwrap_or_else(|_| cfg.get("tools").and_then(|t| t.get("auto_grant")).and_then(Value::as_bool).unwrap_or(true)),
                "mcp": {"servers": mcp_servers, "declared": mcp_decl_merge},
                "skills_count": skills_count,
                "agent": agent_config_view(),
                "media": media_config_view(&cfg),
                "voice": voice_config_view(&cfg),
                "net": net_config_view(&cfg),
                "external_channels": external_channels_view(&cfg),
                "instance_name": std::env::var("REACT_INSTANCE_NAME").unwrap_or_default(),
            },
        }),
    )
    .await
}

fn clean_str_path(s: &str) -> String {
    s.strip_prefix(r"\\?\").unwrap_or(s).to_string()
}

#[cfg(target_os = "windows")]
fn clean_canon_str(p: &std::path::Path) -> String {
    clean_str_path(&p.to_string_lossy())
}

#[cfg(not(target_os = "windows"))]
fn clean_canon_str(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

fn apply_host_extra_dirs_env(dirs: &[String]) {
    if let Ok(s) = serde_json::to_string(dirs) {
        std::env::set_var("WORKSPACE_EXTRA_DIRS", s);
    }
}

fn extra_dirs_view(cfg: &Value) -> Value {
    // env 与 config.json tools.extra_dirs 并集：自动授权由工具进程直接落盘 config.json，
    // host env 可能尚未刷新，两边合并保证设置面板实时显示完整已授权目录。
    let mut out: Vec<Value> = Vec::new();
    let mut push_str = |s: &str| {
        let t = clean_str_path(s.trim());
        if !t.is_empty() && !out.iter().any(|v| v.as_str().map(|x| x.eq_ignore_ascii_case(&t)).unwrap_or(false)) {
            out.push(Value::String(t));
        }
    };
    if let Ok(raw) = std::env::var("WORKSPACE_EXTRA_DIRS") {
        if let Ok(arr) = serde_json::from_str::<Vec<String>>(&raw) {
            for s in &arr {
                push_str(s);
            }
        }
    }
    if let Some(arr) = cfg.get("tools").and_then(|t| t.get("extra_dirs")).and_then(Value::as_array) {
        for s in arr.iter().filter_map(Value::as_str) {
            push_str(s);
        }
    }
    Value::Array(out)
}

/// PUT /api/config：llm → llm-adapter configure（env 热应用）；tools → tools configure（白名单替换）；
/// agent → env 热应用（agent-loop InProcess 自读，下轮对话生效）；media → 校验 + 落盘
/// （持久通道：guest spawn 时 env 固化，改后需重启 host）。全成后 merge 落 config.json
/// （重启由持久通道还原）；任一失败 → 字段级 400 且不落盘（重启即回滚）。
pub(crate) async fn put_config(stream: &mut TcpStream, kernel: &Kernel, body: &[u8]) -> anyhow::Result<()> {
    let Ok(req) = serde_json::from_slice::<Value>(body) else {
        return json_resp(stream, 400, bad_request("body 非法 JSON", None)).await;
    };
    let llm = req.get("llm").filter(|v| v.is_object());
    let tools = req.get("tools").filter(|v| v.is_object());
    let agent = req.get("agent").filter(|v| v.is_object());
    let media = req.get("media").filter(|v| v.is_object());
    // 语音陪练（voice 段）：只落盘 + 重启由持久通道生效（voice 插件在 spawn 时拿 env）。
    let voice = req.get("voice").filter(|v| v.is_object());
    // §八 MCP：仅持久通道（server 子进程生命周期归 tools 插件 init/destroy，无热通道）。
    // PUT 落盘 config.json mcp_servers，改后需重启 host 生效。
    let mcp_servers = req.get("mcp_servers").filter(|v| v.is_object());
    // external_channels：通用外部通道配置段（IM 网关等消费方使用），只落盘不热应用。
    let external_channels = req.get("external_channels").filter(|v| v.is_object());
    // 网络（net 段）：代理 / 镜像 / 超时。只落盘，净下发由 net.rs 在 spawn 联网子进程时
    // 现读 config 完成（改后需重启 host 生效）。
    let net = req.get("net").filter(|v| v.is_object());
    if llm.is_none() && tools.is_none() && agent.is_none() && mcp_servers.is_none() && media.is_none() && external_channels.is_none() && voice.is_none() && net.is_none() {
        return json_resp(
            stream,
            400,
            bad_request("body 需含 llm / tools / agent / mcp_servers / media / external_channels / voice / net 对象", None),
        )
        .await;
    }
    if let Some(llm) = llm {
        let mut payload = json!({"op": "configure"});
        for k in ["provider", "model", "base_url", "api_key"] {
            if let Some(v) = llm.get(k).filter(|v| !v.is_null()) {
                payload[k] = v.clone();
            }
        }
        if let Err(e) = dispatch_or_err(kernel, "llm-adapter", payload).await {
            return json_resp(stream, 400, e).await;
        }
    }
    // tools.extra_dirs：校验目录存在且为文件夹 → tools guest configure（热改 guest env）
    // → 同步 host WORKSPACE_EXTRA_DIRS（供 /files 与下次 spawn）→ 落盘 config.json。
    // enabled 与 extra_dirs 可独立提交（仅改授权目录时不触碰工具白名单）。
    let mut saved_extra_dirs: Option<Vec<String>> = None;
    let mut saved_auto_grant: Option<bool> = None;
    if let Some(tools) = tools {
        let has_enabled = tools.get("enabled").map(|v| v.is_array()).unwrap_or(false);
        let has_extra = tools.get("extra_dirs").is_some();
        let has_ag = tools.get("auto_grant").is_some();
        if !has_enabled && !has_extra && !has_ag {
            return json_resp(stream, 400, bad_request("tools 需含 enabled、extra_dirs 或 auto_grant", Some("enabled"))).await;
        }
        if let Some(agv) = tools.get("auto_grant") {
            let Some(ag) = agv.as_bool() else {
                return json_resp(stream, 400, bad_request("tools.auto_grant 必须是布尔值", Some("auto_grant"))).await;
            };
            saved_auto_grant = Some(ag);
        }
        if tools.get("enabled").is_some() && !has_enabled {
            return json_resp(stream, 400, bad_request("tools.enabled 必须是数组", Some("enabled"))).await;
        }
        let mut payload = json!({"op": "configure"});
        if let Some(ag) = saved_auto_grant {
            payload["auto_grant"] = json!(ag);
        }
        if let Some(enabled) = tools.get("enabled").filter(|v| v.is_array()) {
            payload["enabled"] = enabled.clone();
        }
        if let Some(raw_dirs) = tools.get("extra_dirs") {
            let Some(arr) = raw_dirs.as_array() else {
                return json_resp(stream, 400, bad_request("tools.extra_dirs 必须是字符串数组", Some("extra_dirs"))).await;
            };
            let mut dirs: Vec<String> = Vec::new();
            for item in arr {
                let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return json_resp(stream, 400, bad_request("tools.extra_dirs 元素必须是非空字符串", Some("extra_dirs"))).await;
                };
                let pb = std::path::PathBuf::from(s);
                if !pb.is_absolute() {
                    return json_resp(stream, 400, bad_request(format!("extra_dirs 需为绝对路径: {s}"), Some("extra_dirs"))).await;
                }
                match std::fs::canonicalize(&pb) {
                    Ok(c) if c.is_dir() => {
                        let cs = clean_canon_str(&c);
                        if !dirs.iter().any(|d| d.eq_ignore_ascii_case(&cs)) {
                            dirs.push(cs);
                        }
                    }
                    _ => {
                        return json_resp(stream, 400, bad_request(format!("目录不存在或不是文件夹: {s}"), Some("extra_dirs"))).await;
                    }
                }
            }
            payload["extra_dirs"] = json!(dirs);
        }
        match dispatch_or_err(kernel, "tools", payload).await {
            Ok(v) => {
                if let Some(arr) = v.get("extra_dirs").and_then(Value::as_array) {
                    let dirs: Vec<String> = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(clean_str_path)
                        .collect();
                    apply_host_extra_dirs_env(&dirs);
                    saved_extra_dirs = Some(dirs);
                } else if let Some(arr) = tools.get("extra_dirs").and_then(Value::as_array) {
                    let dirs: Vec<String> = arr.iter().filter_map(Value::as_str).map(clean_str_path).collect();
                    apply_host_extra_dirs_env(&dirs);
                    saved_extra_dirs = Some(dirs);
                }
            }
            Err(e) => return json_resp(stream, 400, e).await,
        }
        if let Some(ag) = saved_auto_grant {
            std::env::set_var("WORKSPACE_AUTO_GRANT", if ag { "1" } else { "0" });
        }
    }
    // agent 段（P5/E1）：数值轻校验 → env 热应用（失败即 400 不落盘）
    // 双模式（0.3.0）：切换 mode 时把预设字段一起落盘（prompt / tools_allow / bash_allow），
    // 保证 config.json 与运行时 env 一致；同模式保存（只改数值）不覆盖用户自定义白名单。
    let mut mode_switched: Option<&'static str> = None;
    if let Some(agent) = agent {
        if let Some(target) = agent.get("mode").and_then(Value::as_str).and_then(config::normalize_mode) {
            let cur = std::env::var("AGENT_MODE").unwrap_or_default();
            if !cur.eq_ignore_ascii_case(target) {
                mode_switched = Some(target);
            }
        }
        if let Err(msg) = apply_agent_to_env(agent) {
            return json_resp(stream, 400, bad_request(msg, Some("agent"))).await;
        }
    }
    // 全成 → merge 落盘（llm 逐字段合并保留未改字段如 api_key；tools.enabled 整体替换）
    let mut cfg = {
        let mut c = config::load_config();
        if c.is_null() {
            c = json!({});
        }
        c
    };
    if let Some(llm) = llm {
        let mut cur = cfg.get("llm").cloned().unwrap_or_else(|| json!({}));
        if let Some(obj) = llm.as_object() {
            for (k, v) in obj {
                if !v.is_null() {
                    cur[k] = v.clone();
                }
            }
        }
        cfg["llm"] = cur;
    }
    if tools.is_some() {
        let mut cur = cfg.get("tools").cloned().unwrap_or_else(|| json!({}));
        if !cur.is_object() {
            cur = json!({});
        }
        if let Some(enabled) = tools.and_then(|t| t.get("enabled")).filter(|v| v.is_array()).cloned() {
            cur["enabled"] = enabled;
        }
        if let Some(dirs) = saved_extra_dirs.clone() {
            cur["extra_dirs"] = json!(dirs);
        }
        if let Some(ag) = saved_auto_grant {
            cur["auto_grant"] = json!(ag);
        }
        cfg["tools"] = cur;
    }
    // agent 段 merge（P5/E1）：逐字段替换（null 不覆盖），未知键原样保留（前向兼容）
    if let Some(agent) = agent.and_then(|a| a.as_object().cloned()) {
        let mut cur = cfg.get("agent").cloned().unwrap_or_else(|| json!({}));
        if !cur.is_object() {
            cur = json!({});
        }
        if let Some(target) = mode_switched {
            if let Some(o) = cur.as_object_mut() {
                if target == config::MODE_SOLO {
                    // solo：清掉调度台人格与 bash 收窄（= 不设限），换成干活工具集
                    o.remove("prompt");
                    o.remove("bash_allow");
                }
            }
            if target == config::MODE_SOLO {
                cur["tools_allow"] = json!(config::SOLO_TOOLS_ALLOW);
            } else {
                cur["prompt"] = json!(config::DISPATCH_PROMPT);
                cur["tools_allow"] = json!(config::DEFAULT_TOOLS_ALLOW);
                cur["bash_allow"] = json!(config::DEFAULT_BASH_ALLOW);
            }
            cur["mode"] = json!(target);
        }
        for (k, v) in agent {
            // 同模式保存不把推断出的 mode 写死：老配置（靠 prompt/tools_allow 推断）一旦写入
            // 显式 mode，下次启动就会按预设覆盖用户自定义的白名单。只有真正切换模式才落 mode。
            if k == "mode" && mode_switched.is_none() {
                continue;
            }
            if !v.is_null() {
                cur[k] = v;
            }
        }
        cfg["agent"] = cur;
    }
    // voice 段 merge（语音陪练）：先校验引擎枚举/URL 形态，再逐字段替换（空串/null 不覆盖
    // 既有值——与 media「留空不修改」同规则）。
    if let Some(voice) = voice.and_then(|v| v.as_object().cloned()) {
        if let Err(msg) = validate_voice(&json!(voice)) {
            return json_resp(
                stream,
                400,
                json!({"ok": false, "error": {"code": "K400", "message": msg}}),
            )
            .await;
        }
        let mut cur = cfg.get("voice").cloned().unwrap_or_else(|| json!({}));
        if cur.as_object().is_none() {
            cur = json!({});
        }
        if let Some(dst) = cur.as_object_mut() {
            for (k, v) in voice {
                let empty = v.as_str().map(|s| s.trim().is_empty()).unwrap_or(false);
                if !v.is_null() && !empty {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        cfg["voice"] = cur;
    }
    // net 段 merge（网络）：先校验（proxy 三态 / registry 形态 / 超时正整数）再逐字段替换
    // （空串/null 不覆盖既有值——与 voice/media 同规则）。
    if let Some(net) = net.and_then(|v| v.as_object().cloned()) {
        if let Err(msg) = validate_net(&json!(net)) {
            return json_resp(
                stream,
                400,
                json!({"ok": false, "error": {"code": "K400", "message": msg}}),
            )
            .await;
        }
        let mut cur = cfg.get("net").cloned().unwrap_or_else(|| json!({}));
        if cur.as_object().is_none() {
            cur = json!({});
        }
        if let Some(dst) = cur.as_object_mut() {
            for (k, v) in net {
                let empty = v.as_str().map(|s| s.trim().is_empty()).unwrap_or(false);
                if !v.is_null() && !empty {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        cfg["net"] = cur;
    }
    // media 段 merge（PLAN §九）：先宽松校验（url 形态/字符串类型），再逐字段替换
    // （null/空串不覆盖既有值——与 llm「留空不修改」同规则；清除配置请直接编辑 config.json）。
    if let Some(media) = media.and_then(|m| m.as_object().cloned()) {
        if let Err(msg) = validate_media(&json!(media)) {
            return json_resp(
                stream,
                400,
                json!({"ok": false, "error": {"code": "K400", "message": msg}}),
            )
            .await;
        }
        let mut cur = cfg.get("media").cloned().unwrap_or_else(|| json!({}));
        for (group, spec) in media {
            if let (Some(dst), Some(src)) = (cur.get_mut(&group).and_then(|v| v.as_object_mut()), spec.as_object()) {
                for (k, v) in src {
                    let empty = v.as_str().map(str::is_empty).unwrap_or(false);
                    if !v.is_null() && !empty {
                        dst.insert(k.clone(), v.clone());
                    }
                }
            } else if spec.is_object() {
                cur[group] = spec.clone();
            }
        }
        cfg["media"] = cur;
    }
    // external_channels merge：通用段只落盘；只接受已知基础类型字段，空串/null 不覆盖既有值，
    // 未知字段保持兼容（原样写入），由消费方自行解释。只回写不生效，消费方下次读取时生效。
    if let Some(external) = external_channels.as_ref().and_then(|e| e.as_object().cloned()) {
        for (section, spec) in external {
            let Some(spec_obj) = spec.as_object() else { continue; };
            let mut cur = cfg.get("external_channels")
                .and_then(|v| v.get(&section))
                .cloned()
                .unwrap_or_else(|| json!({}));
            for (k, v) in spec_obj {
                let bad = match v {
                    Value::Null => false,
                    Value::String(_) | Value::Bool(_) | Value::Number(_) => false,
                    _ => true,
                };
                if bad {
                    return json_resp(
                        stream,
                        400,
                        json!({"ok": false, "error": {"code": "K400", "message": format!("external_channels.{} 只接受 string/bool/number/null", k)}}),
                    )
                    .await;
                }
            }
            if let Some(cur_obj) = cur.as_object_mut() {
                for (k, v) in spec_obj {
                    let empty = v.as_str().map(str::is_empty).unwrap_or(false);
                    if !v.is_null() && !empty {
                        cur_obj.insert(k.clone(), v.clone());
                    }
                }
            } else {
                cur = json!(spec_obj);
            }
            if !cfg.get("external_channels").map(|v| v.is_object()).unwrap_or(false) {
                cfg["external_channels"] = json!({});
            }
            cfg["external_channels"][&section] = cur;
        }
    }
    // §八 MCP merge：按 server 名合并声明（command/cwd 未传则保留原值；env 逐键合并，
    // 前端提交空串环境变量值 = 保持已有 key 不动）。只落盘，重启由持久通道生效。
    if let Some(mcp) = mcp_servers.and_then(|m| m.as_object().cloned()) {
        let mut cur = cfg.get("mcp_servers").cloned().unwrap_or_else(|| json!({}));
        if let Some(obj) = cur.as_object_mut() {
            for (name, spec) in mcp {
                let old = obj.get(&name).cloned().unwrap_or_else(|| json!({}));
                let mut merged = old;
                if let Some(o) = merged.as_object_mut() {
                    if let Some(cmd) = spec.get("command") {
                        if !cmd.is_null() {
                            o.insert("command".into(), cmd.clone());
                        }
                    }
                    if let Some(cwd) = spec.get("cwd") {
                        o.insert("cwd".into(), cwd.clone());
                    }
                    // env 逐键合并：空串/空对象 = 不修改；有值则覆盖
                    if let Some(env_add) = spec.get("env").and_then(Value::as_object) {
                        let env_cur = o.get("env").cloned().unwrap_or_else(|| json!({}));
                        let mut env = env_cur.as_object().cloned().unwrap_or_default();
                        for (k, v) in env_add {
                            if let Some(s) = v.as_str() {
                                if !s.is_empty() {
                                    env.insert(k.clone(), json!(s));
                                }
                            } else if !v.is_null() {
                                env.insert(k.clone(), v.clone());
                            }
                        }
                        o.insert("env".into(), json!(env));
                    }
                }
                obj.insert(name, merged);
            }
        }
        cfg["mcp_servers"] = cur;
    }
    // external_channels 段 merge（外部通道通用配置）：只接受已知键，类型严格校验，
    // 任一非法 → 400 不落盘；空串/null = 不修改（与 media 同规则）。
    const IM_BOOL_KEYS: &[&str] = &["enabled", "enable_dingtalk", "enable_qq"];
    const IM_STR_KEYS: &[&str] = &["host_base", "dingtalk_client_id", "dingtalk_client_secret", "qq_appid", "qq_token", "allow_users", "allow_chats"];
    const IM_NUM_KEYS: &[&str] = &["max_reply_chars", "chat_timeout_secs"];
    if let Some(ec) = external_channels.and_then(|v| v.get("im")).filter(|v| v.is_object()) {
        for (k, v) in ec.as_object().unwrap() {
            if v.is_null() { continue; }
            if IM_BOOL_KEYS.contains(&k.as_str()) && !v.is_boolean() {
                return json_resp(stream, 400, bad_request(format!("external_channels.im.{k} 需为布尔"), Some("external_channels"))).await;
            }
            if IM_STR_KEYS.contains(&k.as_str()) && !v.is_string() {
                return json_resp(stream, 400, bad_request(format!("external_channels.im.{k} 需为字符串"), Some("external_channels"))).await;
            }
            if IM_NUM_KEYS.contains(&k.as_str()) && !v.is_number() && v.as_str().map(|s| s.trim().parse::<f64>().is_ok()).unwrap_or(false) == false {
                return json_resp(stream, 400, bad_request(format!("external_channels.im.{k} 需为数字"), Some("external_channels"))).await;
            }
        }
        let mut cur = cfg.get("external_channels").cloned().unwrap_or_else(|| json!({}));
        let mut im = cur.get("im").cloned().unwrap_or_else(|| json!({}));
        let im_obj = im.as_object_mut().unwrap();
        for (k, v) in ec.as_object().unwrap() {
            let empty = v.as_str().map(str::is_empty).unwrap_or(false);
            if !v.is_null() && !empty {
                im_obj.insert(k.clone(), v.clone());
            }
        }
        cur["im"] = im;
        cfg["external_channels"] = cur;
    }
    match config::persist_config(&cfg) {
        Ok(()) => json_resp(
            stream,
            200,
            json!({"ok": true, "persisted": config::config_file().to_string_lossy()}),
        )
        .await,
        Err(e) => json_resp(
            stream,
            500,
            json!({"ok": false, "error": {"code": "K500", "message": format!("配置已热应用但落盘失败: {e}")}}),
        )
        .await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P1 热通道三态：数组 → 逗号串；空数组 → 哨兵；null → 不修改（与落盘 merge 同规则）。
    ///
    /// 为什么值得一条用例：`apply_agent_to_env` 若把数组交给标量通道的 `to_string()`，
    /// env 会变成字面量 `["a","b"]`，消费方切出来是 `["a"` 和 `"b"]` 两个不存在的名字——
    /// 白名单「生效了」却把所有技能挡掉，且没有任何报错。这条断言直接盯住那个形态。
    #[test]
    fn agent_list_env_three_states() {
        let _guard = crate::config::env_lock();
        let saved: Vec<(String, Option<String>)> = ["AGENT_SKILLS_ALLOW", "AGENT_TOOLS_ALLOW"]
            .iter()
            .map(|k| (k.to_string(), std::env::var(k).ok()))
            .collect();

        // ① 有值 → 逗号串，元素 trim / 丢空串 / 去重
        let n = apply_agent_to_env(&json!({
            "skills_allow": ["  deep-research ", "x", "", "x"],
            "tools_allow": ["read_file", "act_exec"],
        }))
        .unwrap();
        assert_eq!(n, 2);
        assert_eq!(std::env::var("AGENT_SKILLS_ALLOW").unwrap(), "deep-research,x");
        assert_eq!(std::env::var("AGENT_TOOLS_ALLOW").unwrap(), "read_file,act_exec");

        // ② 空数组 → 哨兵（= 一个都不挂，与「未配置」必须可区分）
        apply_agent_to_env(&json!({"skills_allow": []})).unwrap();
        assert_eq!(std::env::var("AGENT_SKILLS_ALLOW").unwrap(), "-");

        // ③ null → 不修改（env 保持哨兵；落盘侧同样跳过 null，两边语义一致）
        apply_agent_to_env(&json!({"skills_allow": null})).unwrap();
        assert_eq!(std::env::var("AGENT_SKILLS_ALLOW").unwrap(), "-");

        // ④ 类型错 → 报错点名（不静默忽略）
        let err = apply_agent_to_env(&json!({"skills_allow": "a,b"})).unwrap_err();
        assert!(err.contains("skills_allow"), "{err}");
        // 标量键照旧
        apply_agent_to_env(&json!({"role": "数据分析", "appendix": "off"})).unwrap();
        assert_eq!(std::env::var("AGENT_ROLE").unwrap(), "数据分析");
        assert_eq!(std::env::var("AGENT_SKILLS_APPENDIX").unwrap(), "off");

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }

    /// 回显三态：未配置 → null；哨兵 → []；有值 → 数组。面板据此区分「全关」与「没配」。
    #[test]
    fn agent_view_distinguishes_unset_and_empty() {
        let _guard = crate::config::env_lock();
        let keys = [
            "AGENT_SKILLS_ALLOW",
            "AGENT_TOOLS_ALLOW",
            "AGENT_ROLE",
            "AGENT_SYSTEM_PROMPT_FILE",
            "AGENT_SKILLS_APPENDIX",
            // PROMPT 是本机 cmd 的提示符变量（缺省 `$P$G`）：不清掉的话本用例在 Windows
            // 上永远拿到一个非空值，「未配置 → null」这条断言就成了环境依赖。
            "PROMPT",
        ];
        let saved: Vec<(String, Option<String>)> =
            keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        for k in keys {
            std::env::remove_var(k);
        }
        let v = agent_config_view();
        assert!(v["skills_allow"].is_null(), "未配置必须回 null，不能回 []: {v}");
        assert!(v["tools_allow"].is_null());
        assert!(v["role"].is_null());
        // 随包调度人格走 `agent.prompt`：面板没有编辑框，但 /api/config 必须回显，
        // 否则「装完到底生效了没」在界面上无从验收。
        assert!(v["prompt"].is_null(), "未配置必须回 null: {v}");

        std::env::set_var("AGENT_SKILLS_ALLOW", "-");
        std::env::set_var("AGENT_TOOLS_ALLOW", "read_file, act_exec");
        std::env::set_var("AGENT_ROLE", "数据分析");
        std::env::set_var("PROMPT", "调度台（Dispatch Chief）");
        let v = agent_config_view();
        assert_eq!(v["skills_allow"], json!([]), "哨兵必须回空数组");
        assert_eq!(v["tools_allow"], json!(["read_file", "act_exec"]));
        assert_eq!(v["role"], "数据分析");
        assert_eq!(v["prompt"], "调度台（Dispatch Chief）", "具名模板名要原样回显（含全角括号）");

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }

    #[test]
    fn external_channels_view_redacts_secrets_only() {
        let cfg = serde_json::json!({
            "external_channels": {"im": {
                "enabled": true,
                "host_base": "http://127.0.0.1:8710",
                "client_id": "app-id",
                "client_secret": "super-secret-1234",
                "token": "tk",
                "api_key": "ak",
                "password": "pw",
                "custom_field": "plain-value"
            }}
        });
        let view = external_channels_view(&cfg);
        let im = view.get("im").unwrap();
        assert_eq!(im["enabled"], true);
        assert_eq!(im["client_id"], "app-id");
        assert_eq!(im["custom_field"], "plain-value");
        let sec = im["client_secret"].as_object().unwrap();
        assert_eq!(sec["key_set"], true);
        assert_eq!(sec["key_tail"], "1234");
        assert!(sec.get("super-secret-1234").is_none());
        assert_eq!(im["token"].as_object().unwrap()["key_tail"], "tk");
        assert_eq!(im["api_key"].as_object().unwrap()["key_tail"], "ak");
        assert_eq!(im["password"].as_object().unwrap()["key_tail"], "pw");
    }

    #[test]
    fn external_channels_view_redacts_all_sections() {
        let cfg = serde_json::json!({
            "external_channels": {
                "im": {"token": "sec-im-token"},
                "webhook": {"api_key": "sec-hook-key", "url": "https://example.test/h"}
            }
        });
        let view = external_channels_view(&cfg);
        assert_eq!(view["im"]["token"]["key_tail"], "oken");
        assert_eq!(view["webhook"]["api_key"]["key_tail"], "-key");
        assert_eq!(view["webhook"]["url"], "https://example.test/h");
    }

    #[test]
    fn external_channels_view_missing_is_empty() {
        let cfg = serde_json::json!({"llm": {}});
        let view = external_channels_view(&cfg);
        assert!(view.as_object().unwrap().is_empty());
    }

    #[test]
    fn agent_config_applies_to_env_and_validates_numbers() {
        // P5/E1：agent 段热通道——合法键落 env、数值键轻校验、未知键忽略。
        // F4：与 config.rs 的两条同类测试共享 MAX_ROUNDS / CHAT_TOKEN_BUDGET 等键
        let _guard = crate::config::env_lock();
        let keys = ["MAX_ROUNDS", "CHAT_TOKEN_BUDGET", "AGENT_SYSTEM_PROMPT", "COMPACT_TRIGGER"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();

        let ok = serde_json::json!({"max_rounds": 12, "token_budget": 500, "system_prompt": "P5 PROMPT", "unknown_key": 1});
        let n = apply_agent_to_env(&ok).expect("valid agent");
        assert_eq!(n, 3, "3 个已知键生效，未知键忽略: n={n}");
        assert_eq!(std::env::var("MAX_ROUNDS").unwrap(), "12");
        assert_eq!(std::env::var("CHAT_TOKEN_BUDGET").unwrap(), "500");
        assert_eq!(std::env::var("AGENT_SYSTEM_PROMPT").unwrap(), "P5 PROMPT");

        // 数值键传字符串数字 → 放行（面板可能以字符串提交）
        let s = serde_json::json!({"compact_trigger": "20"});
        assert!(apply_agent_to_env(&s).is_ok());
        assert_eq!(std::env::var("COMPACT_TRIGGER").unwrap(), "20");

        // 数值键传垃圾 → 400 语义
        let bad = serde_json::json!({"max_rounds": "abc"});
        assert!(apply_agent_to_env(&bad).is_err());

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }

    #[test]
    fn all_agent_runtime_knobs_view_defaults_and_hot_apply() {
        // 前端 Agent 页全量暴露：回显默认值 + 热通道写入 env。
        let _guard = crate::config::env_lock();
        let keys = [
            "CTX_BUDGET_TOKENS",
            "COMPACT_SUMMARY_TOKENS",
            "TOOL_OFFLOAD_CHARS",
            "TEXT_ATTACH_LIMIT",
            "READ_ONLY_NUDGE_AFTER",
            "READ_ONLY_STOP_AFTER",
            "TURN_ROUND_LIMIT",
            "AGENT_MAX_CALL_DEPTH",
            "CTX_HANDOFF_LIMIT",
            "AGENT_MAX_INFLIGHT",
            "AGENT_MAX_TOTAL_INFLIGHT",
        ];
        let saved: Vec<(String, Option<String>)> =
            keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        for k in keys {
            std::env::remove_var(k);
        }
        let v = agent_config_view();
        assert_eq!(v["ctx_budget_tokens"], json!(98304));
        assert_eq!(v["compact_summary_tokens"], json!(1500));
        assert_eq!(v["tool_offload_chars"], json!(8000));
        assert_eq!(v["text_attach_limit"], json!(24000));
        assert_eq!(v["read_only_nudge_after"], json!(30));
        assert_eq!(v["read_only_stop_after"], json!(120));
        assert_eq!(v["turn_round_limit"], json!(150));
        assert_eq!(v["max_call_depth"], json!(2));
        assert_eq!(v["ctx_handoff_limit"], json!(3));
        assert_eq!(v["max_inflight"], json!(8));
        assert_eq!(v["max_total_inflight"], json!(32));

        let n = apply_agent_to_env(&json!({
            "ctx_budget_tokens": 98304,
            "compact_summary_tokens": 1500,
            "tool_offload_chars": 8000,
            "text_attach_limit": 24000,
            "read_only_nudge_after": 30,
            "read_only_stop_after": 120,
            "turn_round_limit": 150,
            "max_call_depth": 2,
            "ctx_handoff_limit": 3,
            "max_inflight": 8,
            "max_total_inflight": 32,
        }))
        .expect("全部新键应可热应用");
        assert_eq!(n, 11);
        assert_eq!(std::env::var("CTX_BUDGET_TOKENS").unwrap(), "98304");
        assert_eq!(std::env::var("AGENT_MAX_INFLIGHT").unwrap(), "8");
        assert_eq!(std::env::var("AGENT_MAX_CALL_DEPTH").unwrap(), "2");
        assert_eq!(std::env::var("CTX_HANDOFF_LIMIT").unwrap(), "3");
        assert_eq!(std::env::var("TEXT_ATTACH_LIMIT").unwrap(), "24000");
        assert!(apply_agent_to_env(&json!({"max_inflight": "abc"})).is_err());
        assert!(apply_agent_to_env(&json!({"max_total_inflight": "abc"})).is_err());

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }

    #[test]
    fn no_progress_limit_is_writable_through_hot_channel() {
        // v0.1.35：该键此前不在 AGENT_NUMERIC_KEYS / agent_config_view，面板无从回显、
        // 也无法通过 PUT 落 env——「原地打转」的唯一熔断只能改文件。此测试守住这条通路。
        let _guard = crate::config::env_lock();
        let saved = std::env::var("NO_PROGRESS_REPEAT_LIMIT").ok();

        let n = apply_agent_to_env(&serde_json::json!({"no_progress_repeat_limit": 4}))
            .expect("合法数值键应通过校验");
        assert_eq!(n, 1);
        assert_eq!(std::env::var("NO_PROGRESS_REPEAT_LIMIT").unwrap(), "4");

        // 面板可能以字符串提交
        assert!(apply_agent_to_env(&serde_json::json!({"no_progress_repeat_limit": "6"})).is_ok());
        assert_eq!(std::env::var("NO_PROGRESS_REPEAT_LIMIT").unwrap(), "6");

        // 垃圾值 → 400 语义
        assert!(apply_agent_to_env(&serde_json::json!({"no_progress_repeat_limit": "abc"})).is_err());

        match saved {
            Some(v) => std::env::set_var("NO_PROGRESS_REPEAT_LIMIT", v),
            None => std::env::remove_var("NO_PROGRESS_REPEAT_LIMIT"),
        }
    }

    #[test]
    fn media_section_validates_urls_and_types() {
        // PLAN §九：media 段轻校验——url 宽松形态 + 字符串类型；未知键忽略。
        let ok = serde_json::json!({
            "image": {"base_url": "https://img.example.com/v1", "model": "img-1", "key": "k", "extra": 1},
            "video": {"base_url": "https://vid.example.com", "submit_url": "/v1/video/submit",
                       "query_url": "https://vid.example.com/v1/video/status?id={task_id}"}
        });
        assert!(validate_media(&ok).is_ok());

        // base_url 非 http(s) → 拒
        let bad_base = serde_json::json!({"image": {"base_url": "img.example.com"}});
        assert!(validate_media(&bad_base).is_err());
        // submit_url 允许相对路径（/ 开头）；裸域名拒
        assert!(validate_media(&serde_json::json!({"video": {"submit_url": "/v1/video/submit"}})).is_ok());
        assert!(validate_media(&serde_json::json!({"video": {"submit_url": "v1/video/submit"}})).is_err());
        // key 非字符串 → 拒
        let bad_key = serde_json::json!({"image": {"key": 123}});
        assert!(validate_media(&bad_key).is_err());
        // 空串/null/组缺省 = 放行
        assert!(validate_media(&serde_json::json!({"image": {"key": ""}})).is_ok());
        assert!(validate_media(&serde_json::json!({"image": {"key": null}})).is_ok());
        assert!(validate_media(&serde_json::json!({})).is_ok());
        // W19：extra 须为对象；null 视为不修改；字符串形态拒
        assert!(validate_media(&serde_json::json!({"video": {"extra": {"mode": "text", "size": "720P"}}})).is_ok());
        assert!(validate_media(&serde_json::json!({"video": {"extra": null}})).is_ok());
        assert!(validate_media(&serde_json::json!({"video": {"extra": "{\"mode\":\"text\"}"}})).is_err());
    }
}
