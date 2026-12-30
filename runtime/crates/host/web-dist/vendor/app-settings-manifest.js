"use strict";
// ── 设置面板的单一事实源（对标 Cherry Studio 的 components/settingsMenu.ts）──
//
// 为什么要有这个文件：改造前同一份页签名单散在 5 处各自维护——
//   index.html 的 data-tab / app-settings.js 的硬编码数组 / 两个测试文件 / 能力总览的 data-goto。
// 加一个页签要人工对齐 5 处，漏一处不报错、只是静默不一致（channels 就是这么活下来的）。
// 现在：**菜单顺序、分组、搜索基线、深链锚点、跳转落点**全部由本文件派生；
// 与 DOM 的对账在 app-settings-shell.js 启动时做，漂移会在 console 报错 + 被 pytest 抓住。
//
// 与 Cherry 的差别（有意为之）：那边是构建期单一事实源，菜单由数组渲染；
// 这里是静态 HTML，导航骨架仍写在 index.html（JS 挂了也点得动），
// 所以「加一个页签」是 2 处（HTML 按钮 + 面板）+ 本文件 1 条，三处互相对账。
//
// 字段：tab / title / group / aliases / fields[]
//   group    null = 顶部不分组（与 Cherry 的 groupKey 可选同构）
//   fields[] {anchor, label, aliases, kind}
//     anchor 必须是 index.html 里真实存在的 id（pytest 会验）
//     kind    '' = 表单控件 / 'block' = 只作跳转落点的区块
//   summary[] {id, label, anchor} —— 能力总览的一行：id 是 app-settings.js 填值的 ov-* 锚点，anchor 是点这行时跳到的落点。
//     概览的列 = RSI_SETTINGS_GROUPS 的声明顺序，行 = 该组各 tab 的 summary 依次拼接——所以加页签只动本文件，概览会自己长出来。
window.RSI_SETTINGS_GROUPS = [
  { key: "model", title: "基础配置" },
  { key: "run", title: "运行与扩展" },
  { key: "memory", title: "记忆" },
  { key: "io", title: "外部连接" },
];

window.RSI_SETTINGS = [
  {
    tab: "llm", title: "大模型", group: "model",
    sub: "选模型、配 API Key",
    guide: "干什么用：配置对话模型、API Key、站点与默认生图/生视频参数。什么时候来：首次使用、想换模型、模型报错或要填新密钥时来；平时聊天切换模型直接点输入框左下的模型胶囊即可。",
    when: "首次使用、换模型、模型报错或填密钥时",
    summary: [{ id: "ov-llm", label: "模型", anchor: "llm-model", icon: "modelscope" }],
    aliases: ["模型", "大模型", "服务商", "接口", "密钥", "生图", "生视频", "路由组", "自动路由"],
    fields: [
      { anchor: "llm-provider", label: "provider 服务商", aliases: ["服务商", "提供商", "接口类型"], kind: "" },
      { anchor: "llm-vgrid", label: "供应商", aliases: ["供应商", "站点", "预设", "一键切换", "logo", "品牌"], kind: "" },
      { anchor: "llm-model", label: "模型（当前生效）", aliases: ["模型", "当前模型", "切换模型"], kind: "" },
      { anchor: "llm-model-custom", label: "自定义模型名", aliases: ["自定义", "模型名", "手填"], kind: "" },
      { anchor: "mpick-q", label: "模型搜索", aliases: ["搜索模型", "找模型", "过滤模型"], kind: "" },
      { anchor: "llm-base", label: "base_url 接口地址", aliases: ["地址", "接口地址", "端点"], kind: "" },
      { anchor: "llm-key", label: "api_key 密钥", aliases: ["密钥", "令牌", "密码"], kind: "" },
      { anchor: "rg-builder", label: "自定义路由组成员模型", aliases: ["成员", "成员模型", "路由组", "自定义"], kind: "" },
      { anchor: "rg-q", label: "路由组目标模型", aliases: ["目标模型", "模型名", "组名"], kind: "" },
      { anchor: "media-img-site", label: "生图站点", aliases: ["生图", "画图", "图片", "站点"], kind: "" },
      { anchor: "media-img-base", label: "生图 base_url", aliases: ["生图地址", "图片接口"], kind: "" },
      { anchor: "media-img-model", label: "生图 model", aliases: ["生图模型", "画图模型"], kind: "" },
      { anchor: "media-img-key", label: "生图 api_key", aliases: ["生图密钥", "画图密钥"], kind: "" },
      { anchor: "voice-asr-engine", label: "语音陪练 ASR 引擎", aliases: ["语音", "听写", "转写", "asr", "whisper"], kind: "" },
{ anchor: "voice-tts-engine", label: "语音陪练 TTS 引擎", aliases: ["朗读", "念出来", "tts", "配音"], kind: "" },
{ anchor: "voice-cloud-base", label: "云端语音 base_url", aliases: ["语音接口", "云端语音"], kind: "" },
{ anchor: "voice-cloud-key", label: "云端语音 api_key", aliases: ["语音密钥"], kind: "" },
{ anchor: "voice-save", label: "保存语音设置", aliases: ["语音保存"], kind: "" },
{ anchor: "media-vid-site", label: "生视频站点", aliases: ["生视频", "视频", "站点"], kind: "" },
      { anchor: "media-vid-base", label: "生视频 base_url", aliases: ["视频地址", "视频接口"], kind: "" },
      { anchor: "media-vid-model", label: "生视频 model", aliases: ["视频模型"], kind: "" },
      { anchor: "media-vid-key", label: "生视频 api_key", aliases: ["视频密钥"], kind: "" },
      { anchor: "media-vid-submit", label: "提交端点 submit_url", aliases: ["提交", "任务提交"], kind: "" },
      { anchor: "media-vid-query", label: "查询端点 query_url", aliases: ["查询", "轮询", "取片"], kind: "" },
      { anchor: "media-vid-extra", label: "站点默认参数 extra", aliases: ["默认参数", "额外参数", "参数"], kind: "" },
    ],
  },
  {
    tab: "tools", title: "工具与目录", group: "model",
    sub: "工具开关与跨目录权限",
    guide: "干什么用：勾选 Agent 可用工具、管理跨目录读写授权与 GitHub 登录。什么时候来：默认已开启「跨目录自动放行并记忆」，日常完全不用管；只有想收窄工具权限或关闭自动放行时才来这里。",
    when: "想限制工具或关闭跨目录自动放行时",
    summary: [{ id: "ov-tools", label: "工具白名单", anchor: "tools-list", icon: "dots" }],
    aliases: ["工具", "白名单", "启用工具", "外接", "登录", "目录", "跨目录", "授权"],
    fields: [
      { anchor: "tools-list", label: "工具白名单", aliases: ["白名单", "勾选", "启用", "工具列表"], kind: "block" },
      { anchor: "git-auth-box", label: "GitHub 登录态", aliases: ["github", "登录", "凭据", "推送"], kind: "block" },
    ],
  },
  {
    tab: "skills", title: "技能", group: "run",
    sub: "安装专业流程包",
    guide: "干什么用：安装、新建和编辑技能（SKILL.md 工作流包）。什么时候来：想教 Agent 一套固定写法或专业流程时来；平时对话直接说需求或用 / 触发即可，不必每次进设置。",
    when: "想教 Agent 固定写法或专业流程时",
    summary: [{ id: "ov-skills", label: "技能", anchor: "skills-list", icon: "dots" }, { id: "ov-pool", label: "技能工具 / MCP", anchor: "tools-list", icon: "route" }],
    aliases: ["技能", "技能库", "总仓库", "安装技能", "自建技能"],
    fields: [
      { anchor: "skills-catalog-q", label: "仓库清单过滤", aliases: ["总仓库", "仓库", "过滤", "清单", "安装"], kind: "" },
      { anchor: "skill-name", label: "技能名称", aliases: ["名称", "目录名"], kind: "" },
      { anchor: "skill-content", label: "SKILL.md 正文", aliases: ["正文", "内容", "技能正文"], kind: "" },
    ],
  },
  {
    tab: "agent", title: "Agent 运行", group: "run",
    sub: "人格、预算与轮次熔断",
    guide: "干什么用：调整调度/Solo 工作模式、系统人格、上下文预算、轮次上限与空转熔断。什么时候来：Agent 爱空转、上下文老不够、想切调度台/Solo 模式或改全局人格时来。",
    when: "Agent 爱空转、上下文不够或改人格时",
    summary: [{ id: "ov-agent", label: "运行参数", anchor: "agent-max-rounds", icon: "dots" }],
    aliases: ["运行参数", "轮次", "预算", "上下文", "压缩", "重试", "提示词", "熔断"],
    fields: [
      { anchor: "agent-mode", label: "工作模式 双模式", aliases: ["模式", "调度模式", "单agent", "solo", "dispatch", "双模式", "调度台"], kind: "" },
      { anchor: "agent-max-rounds", label: "max_rounds 最大轮次", aliases: ["轮次", "最大轮次", "回合"], kind: "" },
      { anchor: "agent-output-dir", label: "产物输出目录", aliases: ["输出目录", "产物", "成品目录"], kind: "" },
      { anchor: "agent-budget-secs", label: "budget_secs 时长预算", aliases: ["时长", "预算", "超时", "秒"], kind: "" },
      { anchor: "agent-token-budget", label: "token_budget 词元预算", aliases: ["词元", "预算", "令牌预算"], kind: "" },
      { anchor: "agent-history-limit", label: "history_limit 历史窗口", aliases: ["历史", "窗口", "条数"], kind: "" },
      { anchor: "agent-compact-trigger", label: "compact_trigger 压缩触发", aliases: ["压缩", "触发", "摘要"], kind: "" },
      { anchor: "agent-compact-keep", label: "compact_keep 压缩保留", aliases: ["保留", "压缩保留"], kind: "" },
      { anchor: "agent-ctx-budget-tokens", label: "ctx_budget_tokens 工作集预算", aliases: ["上下文预算", "工作集", "token预算", "64K", "96K"], kind: "" },
      { anchor: "agent-compact-summary-tokens", label: "compact_summary_tokens 摘要上限", aliases: ["摘要", "压缩摘要", "上限"], kind: "" },
      { anchor: "agent-tool-result-limit", label: "tool_result_limit 工具结果上限", aliases: ["工具结果", "回喂", "上限", "字符"], kind: "" },
      { anchor: "agent-tool-offload-chars", label: "tool_offload_chars 结果落盘阈值", aliases: ["落盘", "offload", "大结果"], kind: "" },
      { anchor: "agent-text-attach-limit", label: "text_attach_limit 附件上限", aliases: ["附件", "文本附件"], kind: "" },
      { anchor: "agent-retry-attempts", label: "retry_attempts 重试次数", aliases: ["重试", "次数", "失败"], kind: "" },
      { anchor: "agent-retry-base-ms", label: "retry_base_ms 退避基数", aliases: ["退避", "毫秒", "基数"], kind: "" },
      { anchor: "agent-llm-context-tokens", label: "llm_context_tokens 上下文窗口", aliases: ["上下文", "窗口", "上限"], kind: "" },
      { anchor: "agent-read-only-nudge-after", label: "read_only_nudge_after 只读提醒", aliases: ["只读", "提醒", "勘察"], kind: "" },
      { anchor: "agent-read-only-stop-after", label: "read_only_stop_after 只读收敛", aliases: ["只读", "收敛", "强停"], kind: "" },
      { anchor: "agent-turn-round-limit", label: "turn_round_limit 回合轮次上限", aliases: ["轮次", "回合上限", "收敛"], kind: "" },
      { anchor: "agent-no-progress-repeat-limit", label: "no_progress_repeat_limit 熔断", aliases: ["熔断", "重复", "卡住", "空转"], kind: "" },
      { anchor: "agent-max-call-depth", label: "max_call_depth 派活深度", aliases: ["派活", "深度", "子代理"], kind: "" },
      { anchor: "agent-ctx-handoff-limit", label: "ctx_handoff_limit 交接次数", aliases: ["交接", "handoff", "换上下文"], kind: "" },
      { anchor: "agent-max-inflight", label: "max_inflight 并发波宽", aliases: ["并发", "波宽", "batching", "wave", "并行"], kind: "" },
      { anchor: "agent-max-total-inflight", label: "max_total_inflight 全局并发", aliases: ["全局并发", "在途", "inflight"], kind: "" },
      { anchor: "agent-role", label: "role 人格描述", aliases: ["人格", "角色", "人设"], kind: "" },
      { anchor: "agent-system-prompt-file", label: "system_prompt_file 人格文件", aliases: ["人格文件", "提示词文件"], kind: "" },
      { anchor: "agent-appendix", label: "appendix 技能附录开关", aliases: ["技能附录", "附录"], kind: "" },
      { anchor: "agent-system-prompt", label: "system_prompt 系统提示词", aliases: ["提示词", "系统提示", "人设", "人格"], kind: "" },
    ],
  },
  {
    tab: "groups", title: "群组", group: "run",
    sub: "高级：多实例互相派活",
    guide: "干什么用：配置多实例名册与编排者，让多个 Agent 实例互相 @ 派活。什么时候来：这是高级多代理玩法，一般用户可忽略——注意它与左栏「Bots 分身」不同：Bots 是有固定人设和记忆的专属助手，适合个人长期使用。",
    when: "需要多个实例互相协作的高级场景",
    summary: [{ id: "ov-groups", label: "群名册", anchor: "groups-list", icon: "route" }],
    aliases: ["群组", "群聊", "群名册", "名册", "多智能体", "协作", "编排", "派活"],
    fields: [
      { anchor: "grp-name", label: "群名称", aliases: ["名字", "群名", "展示名"], kind: "" },
      { anchor: "grp-id", label: "群 id", aliases: ["标识", "短名", "编号"], kind: "" },
      { anchor: "grp-members", label: "成员名册", aliases: ["成员", "加入", "智能体", "在线"], kind: "" },
      { anchor: "grp-orchestrator", label: "编排者", aliases: ["负责", "主持", "派活"], kind: "" },
      { anchor: "groups-list", label: "已有群", aliases: ["群列表", "删除", "离线"], kind: "block" },
    ],
  },
  {
    tab: "memory", title: "记忆", group: "memory",
    sub: "画像与沉淀记忆",
    guide: "干什么用：查看 Agent 对你的画像、偏好和各工作域沉淀的观察结论。什么时候来：觉得它「忘事」「记错你的偏好」或想确认它记住了什么时来。",
    when: "觉得它忘事、记错偏好时",
    summary: [{ id: "ov-mem", label: "画像", anchor: "mem-body", icon: "dots" }, { id: "ov-dom", label: "当前域", anchor: "mem-body", icon: "route" }],
    aliases: ["记忆", "画像", "观察", "域", "记住", "关于我"],
    fields: [
      { anchor: "mem-stat", label: "记忆统计", aliases: ["统计", "多少条", "数量"], kind: "block" },
      { anchor: "mem-body", label: "画像与观察", aliases: ["画像", "观察", "域", "结论"], kind: "block" },
    ],
  },
  {
    tab: "im", title: "IM 机器人", group: "io",
    sub: "钉钉 / QQ 里聊 Agent",
    guide: "干什么用：配置钉钉、QQ 机器人或外部消息回调，让你在 IM 软件里直接给 Agent 发指令。什么时候来：想在钉钉/QQ 里对话时来；如果只是用手机浏览器遥控桌面，请点顶栏的手机图标（无需配置这里）。",
    when: "想在钉钉/QQ 里直接对话时",
    summary: [{ id: "ov-im", label: "IM 通道", anchor: "im-enabled", icon: "dots" }],
    aliases: ["通道", "远程控制", "钉钉", "机器人", "手机", "回调"],
    fields: [
      { anchor: "im-enabled", label: "启用 IM 通道", aliases: ["启用", "开关", "通道开关"], kind: "" },
      { anchor: "im-host-base", label: "Host 回调地址", aliases: ["回调", "本机地址", "host 地址"], kind: "" },
      { anchor: "im-enable-dingtalk", label: "启用钉钉", aliases: ["钉钉", "stream", "钉钉开关"], kind: "" },
      { anchor: "im-dt-id", label: "钉钉 Client ID", aliases: ["钉钉编号", "应用编号"], kind: "" },
      { anchor: "im-dt-secret", label: "钉钉 Client Secret", aliases: ["钉钉密钥", "应用密钥"], kind: "" },
      { anchor: "im-enable-qq", label: "启用 QQ 机器人", aliases: ["机器人", "qq 开关"], kind: "" },
      { anchor: "im-qq-appid", label: "QQ Bot AppID", aliases: ["机器人编号", "应用编号"], kind: "" },
      { anchor: "im-qq-token", label: "QQ Bot Token", aliases: ["机器人令牌", "令牌"], kind: "" },
      { anchor: "im-allow-users", label: "允许的用户 ID", aliases: ["白名单", "用户", "允许"], kind: "" },
      { anchor: "im-allow-chats", label: "允许的会话 ID", aliases: ["会话", "群", "允许"], kind: "" },
      { anchor: "im-max-chars", label: "单条回复最大字符数", aliases: ["字符", "长度", "回复长度"], kind: "" },
      { anchor: "im-timeout", label: "单轮最长等待秒数", aliases: ["超时", "等待", "秒"], kind: "" },
      { anchor: "channels-json", label: "外部通道原始 JSON", aliases: ["原始配置", "通道配置", "高级"], kind: "" },
    ],
  },
  {
    tab: "publish", title: "内容发布", group: "io",
    sub: "小红书 / B站 / 公众号",
    guide: "干什么用：检查小红书、B站、视频号、公众号的发布账号与就绪状态，一键分发成稿。什么时候来：写完文章/视频稿准备发出去，或某个平台登录过期需要检查时来。",
    when: "写完稿件要发到内容平台时",
    summary: [{ id: "ov-pub", label: "分发", anchor: "pub-list", icon: "dots" }],
    aliases: ["分发", "发布", "小红书", "抖音", "视频号", "公众号", "账号"],
    fields: [
      { anchor: "pub-account", label: "默认账号别名", aliases: ["账号", "别名", "发布账号"], kind: "" },
      { anchor: "pub-list", label: "平台就绪状态", aliases: ["平台", "就绪", "能不能发", "登录状态"], kind: "block" },
    ],
  },
];

// 拼音首字母反查：给定字符串返回其汉字首字母串（非汉字原样保留、转小写）。
// 例：「模型」→ 'mx'。搜索 'mx' 能命中「模型」靠的就是它。
// 表在 app-pinyin.js（由 .scratch/build.py 生成并校验覆盖率）。
window.rsiSettingTabs = function () {
  return window.RSI_SETTINGS.map(function (s) { return s.tab; });
};
window.rsiGroupTitle = function (key) {
  if (!key) return "";
  var g = (window.RSI_SETTINGS_GROUPS || []).filter(function (x) { return x.key === key; })[0];
  return g ? g.title : key;
};
