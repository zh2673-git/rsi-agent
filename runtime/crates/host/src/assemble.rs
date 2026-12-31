//! 宿主装配接缝（Phase 1）：`HostSpec` 描述插件清单与开关，`assemble_with(spec)` 执行
//! spawn → 注册 → 探测 → agent-loop。默认 spec（`HostSpec::from_env`）与改造前行为逐项等价。
//!
//! 设计约束：
//! - 只把「装配数据」抽出来；spawn/探测的既有语义（硬依赖 bail、软依赖 warn、并行探测、
//!   bash 沙箱 fail-closed）原样保留；
//! - 不新增运行时概念：发行形态（rsi-agent）只需构造自己的 spec，不复制宿主。

use crate::{agents, config, config::HostConfig, manifests, spawn};
use agent_kernel_kernel::Kernel;
use agent_kernel_sdk::{Envelope, Manifest, PluginId};
use futures::future::join_all;
use react_agent_agent_loop::LoopPolicy;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

/// guest 运行时类型（决定 spawn 方式与解释器）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginRuntime {
    Python,
    NodeTs,
}

/// 启动探测声明：payload + 超时 + 软/硬依赖。
#[derive(Debug, Clone)]
pub struct ProbeSpec {
    pub payload: Value,
    pub timeout_secs: u64,
    pub label: String,
    /// 软依赖：探测失败仅 warn，不阻断启动（assets / llm 云端 ping）。
    pub soft: bool,
}

/// 单个 guest 插件装配声明。
#[derive(Debug, Clone)]
pub struct PluginSpec {
    pub id: String,
    pub runtime: PluginRuntime,
    pub script: PathBuf,
    pub capabilities: Vec<String>,
    pub concurrent: bool,
    pub env: Vec<(String, String)>,
    /// 可选插件：spawn 失败仅 warn（assets 本就是软依赖）。
    pub optional: bool,
    pub probe: Option<ProbeSpec>,
    /// 是否在该插件 env 上执行 bash 沙箱 fail-closed 装配（tools）。
    pub bash_sandbox: bool,
}

/// 宿主装配规格：默认实现由环境变量构造，发行形态可替换。
#[derive(Debug, Clone)]
pub struct HostSpec {
    pub node_id: String,
    pub max_total_inflight: usize,
    pub plugins: Vec<PluginSpec>,
    pub max_rounds: usize,
    /// 启动后按注册表预热技能工具池（R18）。
    pub warm_skill_tools: bool,
    /// agent-loop 策略钩子（默认关闭）。
    pub loop_policy: LoopPolicy,
}

impl HostSpec {
    /// 默认发行形态：memory → llm-adapter → tools → assets，与改造前逐项一致。
    pub fn from_env(cfg: &HostConfig) -> Self {
        let tools_env = {
            let mut env = vec![("WORKSPACE_ROOT".into(), config::workspace_root())];
            env.extend(cfg.passthrough_env());
            env
        };
        let mut assets_env = cfg.passthrough_env();
        assets_env.push(("WORKSPACE_ROOT".into(), config::workspace_root()));
        Self {
            node_id: "react-agent".into(),
            // Q 轮：全局槽位可配（缺省 32；非法值回退缺省，assemble 单测断言不变）。
        max_total_inflight: std::env::var("AGENT_MAX_TOTAL_INFLIGHT").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|n| *n >= 8 && *n <= 1024).unwrap_or(32),
            plugins: {
                let defaults = vec![
                PluginSpec {
                    id: "memory".into(),
                    runtime: PluginRuntime::NodeTs,
                    script: cfg.plugins_dir.join("memory").join("memory_plugin.ts"),
                    capabilities: vec!["memory.session".into(), "session.trace".into()],
                    concurrent: false,
                    env: vec![],
                    optional: false,
                    probe: Some(ProbeSpec {
                        payload: json!({"op": "get", "session_id": "__probe__"}),
                        timeout_secs: 30,
                        label: "memory(ts)".into(),
                        soft: false,
                    }),
                    bash_sandbox: false,
                },
                PluginSpec {
                    id: "llm-adapter".into(),
                    runtime: PluginRuntime::Python,
                    script: cfg.plugins_dir.join("llm_adapter").join("llm_plugin.py"),
                    capabilities: vec!["llm.chat".into()],
                    // R1：abort op 需在流式 chat 中并发受理。
                    concurrent: true,
                    env: cfg.llm_env(),
                    optional: false,
                    probe: Some(ProbeSpec {
                        payload: json!({"op": "chat", "messages": [{"role": "user", "content": "ping"}]}),
                        // 软依赖：网关不可达时 8s 即降级放行（旧值 120s 会让启动/开窗干等两分钟），
                        // 真正的 chat 请求自带超时与重试，启动探测无需等满。
                        timeout_secs: 8,
                        label: format!("llm-adapter(py, provider={})", cfg.llm_provider),
                        soft: true,
                    }),
                    bash_sandbox: false,
                },
                PluginSpec {
                    id: "tools".into(),
                    runtime: PluginRuntime::Python,
                    script: cfg.plugins_dir.join("tools").join("tools_plugin.py"),
                    capabilities: vec!["tools.exec".into()],
                    // T6：插件并发安全已审查（call 仅读 _ENABLED/池；子进程独立）。
                    concurrent: true,
                    env: tools_env,
                    optional: false,
                    probe: Some(ProbeSpec {
                        payload: json!({"op": "list"}),
                        timeout_secs: 30,
                        label: "tools(py)".into(),
                        soft: false,
                    }),
                    bash_sandbox: true,
                },
                PluginSpec {
                    id: "assets".into(),
                    runtime: PluginRuntime::Python,
                    script: cfg.plugins_dir.join("assets").join("assets_plugin.py"),
                    capabilities: vec!["assets.registry".into()],
                    concurrent: false,
                    env: assets_env,
                    optional: true,
                    probe: Some(ProbeSpec {
                        payload: json!({"op": "skills.list"}),
                        timeout_secs: 30,
                        label: "assets(py)".into(),
                        soft: true,
                    }),
                    bash_sandbox: false,
                },
                ];
                // 加载期自发现：`plugins/<dir>/plugin.json` 可禁用/覆盖/追加插件，不用改这里。
                discover_plugins(cfg, defaults)
            },
            max_rounds: cfg.max_rounds,
            warm_skill_tools: true,
            loop_policy: LoopPolicy::from_env(),
        }
    }
}

/// 加载期插件自发现（`plugins/<dir>/plugin.json`，DSH `cordis.patch.yml` 的最小等价物）：
/// - `disabled: true` → 从装配清单里移除该插件（启停只改一行 JSON，不用重编译）；
/// - 同 `id` → 覆盖默认 spec 的字段（缺省字段沿用默认）；
/// - 新 `id` → 追加插件（`order` 决定顺序，缺省按目录名序排在默认插件之后）；
/// - 目录里没有 `plugin.json` → 保持默认清单，行为与改造前逐项一致。
fn discover_plugins(cfg: &HostConfig, defaults: Vec<PluginSpec>) -> Vec<PluginSpec> {
    let mut entries: Vec<(u64, PluginSpec)> = defaults
        .into_iter()
        .map(|p| {
            let order = match p.id.as_str() {
                "memory" => 10,
                "llm-adapter" => 20,
                "tools" => 30,
                "assets" => 40,
                _ => 1000,
            };
            (order, p)
        })
        .collect();
    let Ok(rd) = std::fs::read_dir(&cfg.plugins_dir) else {
        return entries.into_iter().map(|(_, p)| p).collect();
    };
    let mut dirs: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    let mut auto_order = 1000u64;
    for dir in dirs {
        let path = dir.join("plugin.json");
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let d: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("plugin.json 解析失败（{}）: {e}", path.display());
                continue;
            }
        };
        let dir_name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let id = d
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(dir_name);
        if d.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
            entries.retain(|(_, p)| p.id != id);
            continue;
        }
        let base = entries.iter().find(|(_, p)| p.id == id).map(|(_, p)| p.clone());
        let Some(spec) = plugin_spec_from_json(cfg, &d, &id, &dir, base.as_ref(), &path) else { continue };
        let order = match d.get("order").and_then(Value::as_u64) {
            Some(o) => o,
            None => match entries.iter().find(|(_, p)| p.id == id) {
                Some((o, _)) => *o,
                None => {
                    auto_order += 1;
                    auto_order
                }
            },
        };
        if let Some(pos) = entries.iter().position(|(_, p)| p.id == id) {
            entries[pos] = (order, spec);
        } else {
            entries.push((order, spec));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.into_iter().map(|(_, p)| p).collect()
}

/// 把一份 `plugin.json` 描述符解析成 `PluginSpec`（缺省字段沿用同 id 的默认 spec）。
fn plugin_spec_from_json(
    cfg: &HostConfig,
    d: &Value,
    id: &str,
    dir: &std::path::Path,
    base: Option<&PluginSpec>,
    path: &std::path::Path,
) -> Option<PluginSpec> {
    let runtime = match d.get("runtime").and_then(Value::as_str).unwrap_or("python").trim() {
        "node_ts" | "node-ts" | "node" | "ts" => PluginRuntime::NodeTs,
        _ => PluginRuntime::Python,
    };
    let script = match d
        .get("script")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(s) => {
            let p = PathBuf::from(s);
            if p.is_absolute() {
                p
            } else {
                dir.join(p)
            }
        }
        None => match base {
            Some(b) => b.script.clone(),
            None => {
                tracing::warn!("plugin.json 缺 script（{}），跳过", path.display());
                return None;
            }
        },
    };
    let mut env = match d.get("env_preset").and_then(Value::as_str).unwrap_or("") {
        "llm" => cfg.llm_env(),
        "tools" => {
            let mut e = vec![("WORKSPACE_ROOT".to_string(), config::workspace_root())];
            e.extend(cfg.passthrough_env());
            e
        }
        "assets" => {
            let mut e = cfg.passthrough_env();
            e.push(("WORKSPACE_ROOT".to_string(), config::workspace_root()));
            e
        }
        "none" => Vec::new(),
        _ => base.map(|b| b.env.clone()).unwrap_or_default(),
    };
    if let Some(obj) = d.get("env").and_then(Value::as_object) {
        for (k, v) in obj {
            let val = match v.as_str() {
                Some(s) => s.to_string(),
                None => v.to_string(),
            };
            if let Some(slot) = env.iter_mut().find(|(ek, _)| ek == k) {
                slot.1 = val;
            } else {
                env.push((k.clone(), val));
            }
        }
    }
    let probe = match d.get("probe") {
        Some(Value::Null) | Some(Value::Bool(false)) => None,
        Some(p) => {
            let payload = p.get("payload").cloned().unwrap_or_else(|| json!({ "op": "ping" }));
            let label = p
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .replace("{llm_provider}", &cfg.llm_provider);
            Some(ProbeSpec {
                payload,
                timeout_secs: p.get("timeout_secs").and_then(Value::as_u64).unwrap_or(30),
                label,
                soft: p.get("soft").and_then(Value::as_bool).unwrap_or(true),
            })
        }
        None => base.and_then(|b| b.probe.clone()),
    };
    let capabilities = d
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_else(|| base.map(|b| b.capabilities.clone()).unwrap_or_default());
    let flag = |key: &str, fallback: Option<bool>| -> bool {
        d.get(key).and_then(Value::as_bool).or(fallback).unwrap_or(false)
    };
    Some(PluginSpec {
        id: id.to_string(),
        runtime,
        script,
        capabilities,
        concurrent: flag("concurrent", base.map(|b| b.concurrent)),
        env,
        optional: flag("optional", base.map(|b| b.optional)),
        probe,
        bash_sandbox: flag("bash_sandbox", base.map(|b| b.bash_sandbox)),
    })
}

/// 按 spec 装配：按需探测解释器 → 并行 spawn → 注册（可选插件失败 warn）→ 并行探测
/// （硬依赖 bail / 软依赖 warn）→ 技能工具池预热 → 注册 agent-loop。
pub async fn assemble_with(kernel: &Kernel, spec: &HostSpec) -> anyhow::Result<()> {
    let needs_node = spec.plugins.iter().any(|p| p.runtime == PluginRuntime::NodeTs);
    let needs_py = spec.plugins.iter().any(|p| p.runtime == PluginRuntime::Python);
    let node = if needs_node { spawn::find_node() } else { None };
    let py = if needs_py { spawn::find_interpreter() } else { None };
    if needs_node && node.is_none() {
        anyhow::bail!("node 未找到（--experimental-strip-types 需 >= 22.6）");
    }
    if needs_py && py.is_none() {
        anyhow::bail!("python 未找到（guest 需要 grpcio；pip install grpcio httpx）");
    }

    // bash 沙箱装配在建 env 时完成（文件系统级探测；15s 超时）
    let mut envs: Vec<Vec<(String, String)>> = spec.plugins.iter().map(|p| p.env.clone()).collect();
    for (i, p) in spec.plugins.iter().enumerate() {
        if p.bash_sandbox {
            apply_bash_sandbox(&mut envs[i]).await;
        }
    }

    let spawns = spec.plugins.iter().zip(envs.iter()).map(|(p, env)| async move {
        let caps: Vec<&str> = p.capabilities.iter().map(String::as_str).collect();
        let manifest: Manifest = manifests::guest_manifest(&p.id, &caps, p.concurrent);
        match p.runtime {
            PluginRuntime::Python => spawn::spawn_python(py.expect("python checked"), &p.script, manifest, env).await,
            PluginRuntime::NodeTs => spawn::spawn_node_ts(node.expect("node checked"), &p.script, manifest, env).await,
        }
    });
    let results = join_all(spawns).await;

    // 注册（顺序与 spec 一致；可选插件失败降级）
    let mut registered: Vec<bool> = Vec::with_capacity(results.len());
    for (p, r) in spec.plugins.iter().zip(results) {
        match r {
            Ok(plugin) => {
                kernel.register(Arc::new(plugin)).await;
                registered.push(true);
            }
            Err(e) if p.optional => {
                tracing::warn!("spawn {}({}) 失败（软依赖，降级）: {e}", p.id, runtime_name(p.runtime));
                registered.push(false);
            }
            Err(e) => return Err(anyhow::anyhow!("spawn {}({}) 失败: {e}", p.id, runtime_name(p.runtime))),
        }
    }

    // 并行探测：只探测已注册插件（未注册视为探测失败，软依赖仅 warn）
    let probes = spec.plugins.iter().zip(registered.iter()).filter_map(|(p, ok)| {
        let probe_spec = p.probe.clone()?;
        Some(async move {
            let id = p.id.clone();
            let out = if *ok {
                probe(kernel, &id, &probe_spec).await
            } else {
                Err(anyhow::anyhow!("插件未注册"))
            };
            (id, out)
        })
    });
    let probe_results = join_all(probes).await;
    let mut assets_ok = false;
    for (id, out) in probe_results {
        let soft = spec
            .plugins
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.probe.as_ref())
            .map(|p| p.soft)
            .unwrap_or(true);
        match out {
            Ok(()) if id == "assets" => assets_ok = true,
            Ok(()) => {}
            Err(e) if soft => tracing::warn!("{id} 探测失败（软依赖，启动继续）: {e}"),
            Err(e) => return Err(anyhow::anyhow!("{id} 探测失败: {e}")),
        }
    }

    if spec.warm_skill_tools && assets_ok {
        match warm_skill_tools(kernel).await {
            Ok(n) if n > 0 => tracing::info!("技能工具池预热完成（{n} 个技能装载）"),
            Ok(_) => {}
            Err(e) => tracing::warn!("技能工具池预热失败（不阻断启动，chat 侧开局会重试）: {e}"),
        }
    }

    kernel
        .register(react_agent_agent_loop::new_with_policy(spec.max_rounds, spec.loop_policy))
        .await;
    tracing::info!(
        "agent-loop registered (max_rounds={}, contract_first={}, verify_before_final={})",
        spec.max_rounds,
        spec.loop_policy.contract_first,
        spec.loop_policy.verify_before_final
    );

    // P2：跨实例 agent 派活（`agents.call`）。注册在 agent-loop 之后——agent-loop 声明
    // 三条硬依赖（memory.session / llm.chat / tools.exec）但不依赖 agents.call，
    // 所以先后不影响依赖解析；放这里读起来是「主循环先立，再挂派活通道」。
    //
    // 为什么必须在宿主进程里注册一个插件而不是只加一个 web 路由：模型侧的 `call_agent`
    // 保留工具需要「名字 → 端口」的能力寻址，agent-loop 自己没有端口表。落在能力层，
    // 前端 `@名字` 与模型工具两个入口共用同一份实现（见 `agents.rs` 头注释）。
    kernel.register(Arc::new(agents::AgentsPlugin::new())).await;
    tracing::info!("agents registered (capability {})", agents::CAP_AGENTS);
    Ok(())
}

fn runtime_name(runtime: PluginRuntime) -> &'static str {
    match runtime {
        PluginRuntime::Python => "py",
        PluginRuntime::NodeTs => "ts",
    }
}

/// R18：技能工具池启动预热——从 skills.list 一次性取回工具清单路径，并发 tools.install（幂等）。
/// 旧实现逐技能 skills.load → tools.install，18 个技能 = 36 次串行 gRPC + assets 每次重扫目录；
/// 现在 skills.list 已带 tools_manifest_path（仅声明了 tools 的技能），省掉整轮 load 往返。
async fn warm_skill_tools(kernel: &Kernel) -> anyhow::Result<usize> {
    let list = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        kernel.dispatch(Envelope::new(PluginId::new("assets"), json!({"op": "skills.list"}))),
    )
    .await
    .map_err(|_| anyhow::anyhow!("skills.list 探测超时"))??;
    let jobs: Vec<(String, String, String)> = list
        .get("skills")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let name = s.get("name").and_then(Value::as_str)?;
            let path = s.get("tools_manifest_path").and_then(Value::as_str)?;
            if path.is_empty() {
                return None;
            }
            let origin = s.get("origin").and_then(Value::as_str).unwrap_or("user");
            Some((name.to_string(), path.to_string(), origin.to_string()))
        })
        .collect();
    // 工具插件 concurrent=true；并发 install 互不依赖，join_all 把 N×15s 串行降到单次最慢。
    let installs = jobs.into_iter().map(|(name, path, origin)| async move {
        let r = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            kernel.dispatch(Envelope::new(PluginId::new("tools"), json!({"op": "install", "path": path, "skill": name, "origin": origin}))),
        )
        .await;
        (name, r)
    });
    let mut warmed = 0usize;
    for (name, r) in join_all(installs).await {
        match r {
            Ok(Ok(resp)) if resp.get("ok") == Some(&json!(true)) => warmed += 1,
            Ok(Ok(other)) => tracing::warn!("技能工具预热装载失败（skill={name}）: {other:?}"),
            Ok(Err(e)) => tracing::warn!("技能工具预热 dispatch 失败（skill={name}）: {e}"),
            Err(_) => tracing::warn!("技能工具预热超时（skill={name}，>15s）"),
        }
    }
    Ok(warmed)
}

/// bash 沙箱装配（05 §2.1 宿主层 fail-closed）：
/// 默认 BASH_SANDBOX=on —— 探测同目录 sandbox-run 助手，通过则向 tools 传 SANDBOX_HELPER；
/// 探测失败/助手缺失/取值非法 → 把 bash 移出 TOOLS_ENABLED（拒绝执行，绝不静默降级为无沙箱直跑）；
/// 仅 BASH_SANDBOX=off 显式豁免时无沙箱直跑（bash 描述如实声明）。
pub(crate) async fn apply_bash_sandbox(tools_env: &mut Vec<(String, String)>) {
    let mode = std::env::var("BASH_SANDBOX").unwrap_or_else(|_| "on".into());
    let helper = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("sandbox-run.exe")));
    match config::resolve_bash_sandbox(&mode, helper) {
        config::BashSandbox::ExplicitOff => {
            tracing::info!("bash 沙箱已显式关闭（BASH_SANDBOX=off）：bash 将以完整用户权限直跑");
        }
        config::BashSandbox::Sandboxed { helper } => match probe_sandbox(&helper).await {
            Ok(()) => {
                tracing::info!("bash 沙箱就绪（sandbox-run 受限令牌助手探测通过）");
                tools_env.push(("SANDBOX_HELPER".into(), helper.to_string_lossy().into_owned()));
            }
            Err(e) => deny_bash(tools_env, &format!("沙箱助手探测失败: {e}")),
        },
        config::BashSandbox::Denied(reason) => deny_bash(tools_env, &reason),
    }
}

fn deny_bash(tools_env: &mut Vec<(String, String)>, reason: &str) {
    let idx = tools_env.iter().position(|(k, _)| k == "TOOLS_ENABLED");
    let list: Vec<String> = match idx.and_then(|i| tools_env.get(i)) {
        Some((_, v)) => v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
        None => config::ALL_TOOL_NAMES.iter().map(|s| s.to_string()).collect(),
    };
    if list.iter().any(|n| n == "bash") {
        let filtered: Vec<String> = list.into_iter().filter(|n| n != "bash").collect();
        let v = filtered.join(",");
        match idx {
            Some(i) => tools_env[i].1 = v,
            None => tools_env.push(("TOOLS_ENABLED".into(), v)),
        }
        tracing::warn!(
            "bash 沙箱不可用，已 fail-closed 将 bash 移出 TOOLS_ENABLED（{reason}）。如接受无沙箱直跑请设 BASH_SANDBOX=off"
        );
    } else {
        tracing::warn!("bash 沙箱不可用（{reason}）；TOOLS_ENABLED 本就未含 bash，无需调整");
    }
}

/// 沙箱助手探测：真实走一次受限令牌执行（cmd /c exit 0），15s 超时。
async fn probe_sandbox(helper: &std::path::Path) -> anyhow::Result<()> {
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        tokio::process::Command::new(helper).arg("probe").output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("探测超时（15s）"))??;
    if out.status.success() {
        Ok(())
    } else {
        anyhow::bail!(
            "exit={:?} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
}

async fn probe(kernel: &Kernel, target: &str, spec: &ProbeSpec) -> anyhow::Result<()> {
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(spec.timeout_secs),
        kernel.dispatch(Envelope::new(PluginId::new(target), spec.payload.clone())),
    )
    .await
    .map_err(|_| anyhow::anyhow!("{} 探测超时（>{}s）", spec.label, spec.timeout_secs))?
    .map_err(|e| anyhow::anyhow!("{} dispatch 失败: {e}", spec.label))?;
    if r.get("ok") != Some(&json!(true)) {
        anyhow::bail!("{} 探测失败: {r}", spec.label);
    }
    tracing::info!("{} 探测通过", spec.label);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_spec_matches_legacy_assembly() {
        let cfg = HostConfig::from_env();
        let spec = HostSpec::from_env(&cfg);
        assert_eq!(spec.node_id, "react-agent");
        assert_eq!(spec.max_total_inflight, 32);
        assert_eq!(spec.max_rounds, cfg.max_rounds);
        // 注册顺序与改造前一致（voice 由 runtime/plugins/voice/plugin.json 按 order=50 自发现排在最后）
        let ids: Vec<&str> = spec.plugins.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["memory", "llm-adapter", "tools", "assets", "voice"]);
        // 关键语义：llm/tools 并发；assets 可选；只有 tools 走 bash 沙箱
        assert!(spec.plugins[1].concurrent);
        assert!(spec.plugins[2].concurrent);
        assert!(spec.plugins[3].optional);
        assert!(spec.plugins[2].bash_sandbox);
        assert!(!spec.plugins[0].bash_sandbox);
        // 每个插件都有探测；llm/assets 为软依赖
        assert!(spec.plugins.iter().all(|p| p.probe.is_some()));
        assert!(spec.plugins[1].probe.as_ref().unwrap().soft);
        assert!(spec.plugins[3].probe.as_ref().unwrap().soft);
        assert!(spec.warm_skill_tools);
    }

    /// 加载期自发现：plugin.json 可禁用默认插件、覆盖字段、追加新插件（按 order 排序）。
    #[test]
    fn plugin_json_can_disable_override_and_add_plugins() {
        let dir = std::env::temp_dir().join(format!("rsi-plugins-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("memory")).unwrap();
        std::fs::create_dir_all(dir.join("extra")).unwrap();
        std::fs::write(dir.join("memory").join("plugin.json"), r#"{"id":"memory","disabled":true}"#).unwrap();
        std::fs::write(
            dir.join("extra").join("plugin.json"),
            r#"{"id":"extra","runtime":"python","script":"extra_plugin.py","capabilities":["extra.cap"],"concurrent":true,"env":{"FOO":"bar"},"probe":{"payload":{"op":"ping"},"timeout_secs":5,"label":"extra(py)","soft":true},"order":50}"#,
        )
        .unwrap();
        let mut cfg = HostConfig::from_env();
        cfg.plugins_dir = dir.clone();
        let spec = HostSpec::from_env(&cfg);
        let ids: Vec<&str> = spec.plugins.iter().map(|p| p.id.as_str()).collect();
        assert!(!ids.contains(&"memory"), "disabled 的插件不应装配: {ids:?}");
        assert_eq!(ids, ["llm-adapter", "tools", "assets", "extra"], "默认插件保留 + 新插件按 order 排: {ids:?}");
        let extra = spec.plugins.iter().find(|p| p.id == "extra").unwrap();
        assert_eq!(extra.script, dir.join("extra").join("extra_plugin.py"));
        assert_eq!(extra.env, vec![("FOO".to_string(), "bar".to_string())]);
        assert!(extra.concurrent);
        assert_eq!(extra.probe.as_ref().unwrap().timeout_secs, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_spec_loop_policy_is_off_without_env() {
        // 默认发行形态不得自行开启 RSI 钩子（除非显式 env/config 开启）。
        let keys = ["RSI_CONTRACT_FIRST", "RSI_VERIFY_BEFORE_FINAL"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        for k in keys {
            std::env::remove_var(k);
        }
        let cfg = HostConfig::from_env();
        let spec = HostSpec::from_env(&cfg);
        assert_eq!(spec.loop_policy, LoopPolicy::default());
        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}
