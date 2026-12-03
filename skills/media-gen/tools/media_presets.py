"""媒体站点预设（纯数据，media-gen 技能内自包含）。

为什么放在技能里：`runtime/plugins/llm_adapter/` 是宿主受保护区（write_file 直接
CORE_PROTECTED），而技能目录可写。llm_adapter 侧用 importlib 按 SKILLS_DIR 读本文件，
缺失则降级为「无预设」——预设是**软依赖**，宿主不该因为技能被卸掉就报错。

设计口径（与 presets.py 的 LLM 站点清单同构，差异只有两处）：
1. LLM 站点 = 一套 OpenAI 协议；生图/生视频 = 每站一套私有协议。故每条预设带
   `proto`，让 media_gen.py 的 probe 知道怎么鉴权探活、让前端知道要填哪些字段。
2. 同一站点可以**既生图又生视频**（智谱/硅基流动/百炼），故 image / video 两段各自
   成对象，前端按「这一区支持哪些站」分别渲染下拉。

关于「扫码即用」——**本文件不宣称免 key**：
实测（2026-12-03）所有可生图站点都要 API key；Pollinations 匿名额度已取消
（连续 6 次全 401 "A valid API key is required"）。所以这里能做的极限是
「选站点 → 端点/模型自动填好 → 申请 key 外链直达 → 一键测通」，把 5 步配置压成 2 步。

字段说明：
- id / name        站点 id 与显示名（id 同时用于 localStorage 记忆 key：media:<id>）
- key_url          申请 key 的直达页（前端渲染成「申请 key ↗」外链）
- requires_key     是否必须 key（本地网关为 False）
- free_note        免费额度/价格的一句话说明（**只在有官方口径或实测时写**，不确定就留空）
- login            登录式来源（可灵/即梦这类「官方 CLI + 账号登录」的站点）才有的块：
    kind            登录方式：cli-oauth（浏览器 OAuth）/ cli-token（粘 sessionid）/ none
    cli             可执行名（kling / jimeng）；实际路径可用 <CLI>_BIN 或 MEDIA_CLI_DIR 覆盖
    install_cmd     没装时给用户复制的安装命令
    login_cmd       登录命令（cli-oauth 需人在浏览器点，宿主不代跑——会阻塞到超时）
    status_cmd      探测登录态的命令（退出码 0 = 已登录）
    models_cmd      取模型清单的命令
    interactive     是否必须人机交互（true 时面板只给命令，不做一键执行）
- image / video    该站点在该场景下的端点与模型：
    base_url        API 根（video 的相对 submit/query 以它为基拼接）
                    登录式来源（proto 以 cli- 开头）填 https://cli-only.invalid/<cli>：
                    **这是标识不是端点**（RFC 2606 保留域，永不解析），只为让
                    media.image.base_url 通过宿主校验、并让面板按 base_url 反查出站点 id。
                    proto=cli-kling / cli-jimeng 时请求根本不走 HTTP，由 cli_adapter 转成
                    `kling ...` / `jimeng ...` 子进程调用。
    submit_url      video 专用：提交端点（绝对或相对）
    query_url       video 专用：查询端点，支持 {task_id}/{id} 占位
    models          [{name, free, note}]；name 为空串表示「必填但站点自选」
    proto           协议标识：openai-image（同步 data[]）/ async-task（task_id 轮询）/
                    zhipu-image / dashscope-native / openai-video / zhipu-video
    extra           video 专用：站点默认参数（写进 media.video.extra）
"""

# 免费额度的口径只写能坐实的：官方文档明示免费，或本轮实测。其余留空。
PRESETS: list[dict] = [
    {
        "id": "modelscope",
        "name": "ModelScope 魔搭",
        "key_url": "https://modelscope.cn/my/myaccesstoken",
        "requires_key": True,
        "free_note": "绑定阿里云账号后每日有一定免费调用额度（按模型发放，以站点控制台为准）",
        "image": {
            "base_url": "https://api-inference.modelscope.cn/v1",
            "proto": "async-task",
            "models": [
                {"name": "Qwen/Qwen-Image", "free": True, "note": "中文出字好，异步任务式（此协议 image_gen 原生支持）"},
            ],
        },
        "video": {
            "base_url": "https://api-inference.modelscope.cn/v1",
            "submit_url": "/videos/generations",
            "query_url": "/tasks/{task_id}",
            "proto": "async-task",
            # 实测（无效 key 探，不花钱）：Wan-AI/Wan2.1-T2V-1.3B → 401 鉴权失败（=模型被接受，只是没 key）；
            # Wan2.1-T2V-14B / Wan2.2-T2V-A14B → 400 unsupported video model（=模型名不被这个端点接受）。
            # 故只保留被接受的这一个，别再把 14B 写进来让用户白踩一次。
            "models": [
                {"name": "Wan-AI/Wan2.1-T2V-1.3B", "free": False,
                 "note": "端点已接受该模型名（401 才说明模型名对、只缺 key）；具体计费以站点为准"},
            ],
        },
    },
    {
        "id": "zhipu",
        "name": "智谱 GLM",
        "key_url": "https://open.bigmodel.cn/usercenter/apikeys",
        "requires_key": True,
        "free_note": "cogview-3-flash（图）与 cogvideox-flash（视频）官方标为免费",
        "image": {
            "base_url": "https://open.bigmodel.cn/api/paas/v4",
            "proto": "zhipu-image",
            "models": [
                {"name": "cogview-3-flash", "free": True, "note": "官方免费；同步返回 data[].url"},
                {"name": "cogview-4", "free": False, "note": "付费，出图质量更高"},
            ],
        },
        "video": {
            "base_url": "https://open.bigmodel.cn/api/paas/v4",
            "submit_url": "/videos/generations",
            "query_url": "/async-result/{task_id}",
            "proto": "zhipu-video",
            "models": [
                {"name": "cogvideox-flash", "free": True, "note": "官方免费；提交后轮询 async-result"},
            ],
        },
    },
    {
        "id": "siliconflow",
        "name": "硅基流动 SiliconFlow",
        "key_url": "https://cloud.siliconflow.cn/account/ak",
        "requires_key": True,
        "free_note": "部分模型标注免费（模型广场筛「免费」），注册赠送额度",
        "image": {
            "base_url": "https://api.siliconflow.cn/v1",
            "proto": "openai-image",
            "models": [
                {"name": "Kwai-Kolors/Kolors", "free": False, "note": "中文海报/人像常用"},
                {"name": "black-forest-labs/FLUX.1-schnell", "free": True, "note": "标注免费，速度快"},
            ],
        },
        "video": {
            "base_url": "https://api.siliconflow.cn/v1",
            "submit_url": "/video/submit",
            "query_url": "/video/status?task_id={task_id}",
            "proto": "openai-video",
            "models": [
                {"name": "Wan-AI/Wan2.1-T2V-14B", "free": False, "note": ""},
            ],
        },
    },
    {
        "id": "dashscope",
        "name": "阿里百炼 DashScope",
        "key_url": "https://bailian.console.aliyun.com/?apiKey=1",
        "requires_key": True,
        "free_note": "新用户各模型有免费额度（如 wanx 系列 500 次，以控制台为准）",
        "image": {
            "base_url": "https://dashscope.aliyuncs.com/api/v1",
            "proto": "dashscope-native",
            "models": [
                {"name": "wanx2.1-t2i-turbo", "free": False, "note": "原生异步 submit+poll（必带 X-DashScope-Async: enable）"},
            ],
        },
        "video": {
            "base_url": "https://dashscope.aliyuncs.com/api/v1",
            "submit_url": "/services/aigc/video-generation/video-synthesis",
            "query_url": "/tasks/{task_id}",
            "proto": "dashscope-native",
            "models": [
                {"name": "wan2.1-t2v-turbo", "free": False, "note": ""},
            ],
        },
    },
    {
        # 登录式来源之一：可灵（快手 klingai.com）。官方 CLI `@klingai/cli-cn` 是唯一入口——
        # 没有公开的「用账号 cookie 直调」协议，登录态落在 ~/.kling/.credentials，
        # 生成是异步任务（generationId）。故本预设 proto=cli-kling，请求不走 HTTP。
        # 模型清单**不写死**：CLI `--help` 明说「不会自动选择模型，从 who_am_i 返回值中选」，
        # 而模型名会随账号档位变化——写死等于给用户一个多半不对的名字。
        # 面板/工具用 media_gen op=models 在登录后现拉（kling who_am_i --quiet）。
        "id": "kling-cn",
        "name": "可灵 Kling（登录 · 国内站）",
        "key_url": "https://app.klingai.com/cn/",
        "requires_key": False,
        "free_note": "用可灵账号的免费额度（每日积分，以站点控制台为准）；不需要 API key，只需登录一次",
        "login": {
            "kind": "cli-oauth",
            "cli": "kling",
            "install_cmd": "npm i -g @klingai/cli-cn",
            "login_cmd": "kling login",
            "status_cmd": "kling who_am_i --quiet",
            "models_cmd": "kling who_am_i --quiet",
            "interactive": True,
            "note": "点「登录」会在浏览器开可灵授权页，5 分钟内点完；登录会先清掉本机原有可灵登录态。",
        },
        "image": {
            "base_url": "https://cli-only.invalid/kling",
            "proto": "cli-kling",
            "models": [],
        },
        "video": {
            "base_url": "https://cli-only.invalid/kling",
            "submit_url": "",
            "query_url": "",
            "proto": "cli-kling",
            "models": [],
        },
    },
    {
        # 登录式来源之二：即梦（剪映 jimeng.jianying.com）。CLI `jimeng-cli` 走 token 池，
        # 一个 token = 一个账号的会话；`jimeng login` 无参数时会拉起 Chrome 要 Python 3，
        # 所以面板主推「粘 sessionid」这条更轻的路（cli-token）。
        "id": "jimeng",
        "name": "即梦 Jimeng（登录 · 国内站）",
        "key_url": "https://jimeng.jianying.com/",
        "requires_key": False,
        "free_note": "用即梦账号的每日积分；不需要 API key，登录一次后 token 存进本机 token 池",
        "login": {
            "kind": "cli-token",
            "cli": "jimeng",
            "install_cmd": "npm i -g jimeng-cli",
            "login_cmd": "jimeng token add --token <sessionid> --region cn",
            "status_cmd": "jimeng token pool --json",
            "models_cmd": "jimeng models list --json",
            "interactive": False,
            "note": "在 jimeng.jianying.com 登录后按 F12 → Application → Cookies，复制 sessionid 的值粘进上面的命令。",
        },
        "image": {
            "base_url": "https://cli-only.invalid/jimeng",
            "proto": "cli-jimeng",
            # 只有 CLI `--help` 里明写的默认值才写进来；其余模型登录后 op=models 现列。
            "models": [
                {"name": "jimeng-4.5", "free": False, "note": "CLI 生图默认模型（4.x 写法，见 image generate --help）"},
            ],
        },
        "video": {
            "base_url": "https://cli-only.invalid/jimeng",
            "submit_url": "",
            "query_url": "",
            "proto": "cli-jimeng",
            "models": [
                {"name": "jimeng-video-3.0", "free": False, "note": "CLI 生视频默认模型（见 video generate --help）"},
                {"name": "jimeng-video-seedance-2.0-fast", "free": False, "note": "omni_reference 模式的默认模型"},
            ],
        },
    },
    {
        "id": "local-gw",
        "name": "本机网关（免 key，需先在网关里选图模型）",
        "key_url": "",
        "requires_key": False,
        "free_note": "走本机网关的免费额度；但网关必须先配好 imageGen 模型，否则报 no image model is set up",
        "image": {
            "base_url": "http://127.0.0.1:3425/v1",
            "proto": "openai-image",
            # 空列表是刻意的：网关的出图能力由「网关自己选中的 icon 模型」决定
            # （没选就报 no image model is set up），宿主这边无从枚举，
            # 写死任何名字都会和网关实际状态错位 —— 面板允许手填模型名兜底。
            "models": [],
        },
    },
    {
        "id": "custom",
        "name": "自定义站点",
        "key_url": "",
        "requires_key": False,
        "free_note": "",
        "image": {"base_url": "", "proto": "openai-image", "models": []},
        "video": {"base_url": "", "submit_url": "", "query_url": "", "proto": "openai-video", "models": []},
    },
]


def by_id(pid: str) -> dict | None:
    """按 id 取预设；未知 id 返回 None（调用方给缺省，不抛）。"""
    for p in PRESETS:
        if p.get("id") == pid:
            return p
    return None


def proto_for_media(kind: str, sec: dict) -> str:
    """当前 media.<kind> 段走哪条协议。

    判据顺序（改前必读）：
    1. 配置里显式写了 proto（面板高级项/手改 config.json）→ 用它；
    2. 否则按 base_url 反查预设——面板保存的是 base_url，proto 不落库（会随预设升级而变，
       落库反而会把用户钉在旧协议上）；
    3. 都查不到 → openai 兼容缺省（历史行为，不能变，否则老配置全部失效）。
    """
    kind = "video" if kind == "video" else "image"
    explicit = str((sec or {}).get("proto") or "").strip()
    if explicit:
        return explicit
    base = str((sec or {}).get("base_url") or "").strip().rstrip("/")
    if base:
        for p in PRESETS:
            arm = p.get(kind)
            if isinstance(arm, dict) and str(arm.get("base_url") or "").rstrip("/") == base:
                return str(arm.get("proto") or "")
    return "openai-video" if kind == "video" else "openai-image"


def for_media(kind: str) -> list[dict]:
    """该场景（image/video）支持的站点：只挑带对应段的预设，custom 永远排最后。"""
    kind = "video" if kind == "video" else "image"
    out = [p for p in PRESETS if isinstance(p.get(kind), dict) and p.get("id") != "custom"]
    out += [p for p in PRESETS if isinstance(p.get(kind), dict) and p.get("id") == "custom"]
    return out


def as_payload() -> dict:
    """给前端/API 的载荷：全量预设 + 两个场景各自可用的站点 id 顺序。"""
    return {
        "presets": PRESETS,
        "media": {
            "image": [p["id"] for p in for_media("image")],
            "video": [p["id"] for p in for_media("video")],
        },
    }