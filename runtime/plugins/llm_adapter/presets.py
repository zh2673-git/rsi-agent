"""OpenAI 兼容站点预设清单（纯数据，非 provider pack——无 PROVIDER 导出，registry 自动跳过）。

「站点」= OpenAI 兼容协议 + 特定 base_url 的托管服务（ModelScope / 硅基流动 / OpenRouter 等）。
协议完全相同，差异只有 base_url + api_key + 模型列表，故不做每站点 provider pack（全是样板），
以数据驱动切换：前端「站点」下拉一键选择 → base_url / key 联动 → 保存走既有
PUT /api/config → configure op 热应用（Phase 4-1 通道，零重启零契约改动）。

清单为纯数据，按需增改本文件即可；`custom` 条目保留空 base_url 供手填任意站点。
"""

PRESETS: list[dict] = [
    {"id": "modelscope", "name": "ModelScope 魔搭", "short": "魔搭", "base_url": "https://api-inference.modelscope.cn/v1", "key_url": "https://modelscope.cn/my/myaccesstoken", "icon": "modelscope"},
    {"id": "siliconflow", "name": "硅基流动 SiliconFlow", "short": "硅基流动", "base_url": "https://api.siliconflow.cn/v1", "key_url": "https://cloud.siliconflow.cn/account/ak", "icon": "siliconcloud"},
    {"id": "openrouter", "name": "OpenRouter", "short": "OpenRouter", "base_url": "https://openrouter.ai/api/v1", "key_url": "https://openrouter.ai/keys", "icon": "openrouter"},
    {"id": "deepseek", "name": "DeepSeek 官方", "short": "DeepSeek", "base_url": "https://api.deepseek.com/v1", "key_url": "https://platform.deepseek.com/api_keys", "icon": "deepseek"},
    {"id": "moonshot", "name": "月之暗面 Kimi", "short": "Kimi", "base_url": "https://api.moonshot.cn/v1", "key_url": "https://platform.moonshot.cn/console/api-keys", "icon": "moonshot"},
    {"id": "dashscope", "name": "阿里百炼（兼容模式）", "short": "百炼", "base_url": "https://dashscope.aliyuncs.com/compatible-mode/v1", "key_url": "https://bailian.console.aliyun.com/?apiKey=1", "icon": "qwen"},
    {"id": "zhipu", "name": "智谱 GLM", "short": "智谱", "base_url": "https://open.bigmodel.cn/api/paas/v4", "key_url": "https://open.bigmodel.cn/usercenter/apikeys", "icon": "zhipu"},
    {"id": "ark", "name": "火山方舟 豆包", "short": "豆包", "base_url": "https://ark.cn-beijing.volces.com/api/v3", "key_url": "https://console.volcengine.com/ark/region:ark+cn-beijing/apiKey", "icon": "volcengine"},
    {"id": "hunyuan", "name": "腾讯混元", "short": "混元", "base_url": "https://api.hunyuan.cloud.tencent.com/v1", "key_url": "https://console.cloud.tencent.com/hunyuan/api-key", "icon": "hunyuan"},
    {"id": "minimax", "name": "MiniMax", "short": "MiniMax", "base_url": "https://api.minimaxi.com/v1", "key_url": "https://platform.minimax.cn/console/keys", "icon": "minimax"},
    {"id": "qianfan", "name": "百度千帆", "short": "千帆", "base_url": "https://qianfan.baidubce.com/v2", "key_url": "https://console.bce.baidu.com/iam/#/iam/apikey/list", "icon": "baidu"},
    {"id": "baichuan", "name": "百川智能", "short": "百川", "base_url": "https://api.baichuan-ai.com/v1", "key_url": "https://platform.baichuan-ai.com/console/apikey", "icon": "baichuan"},
    {"id": "stepfun", "name": "阶跃星辰 StepFun", "short": "阶跃", "base_url": "https://api.stepfun.com/v1", "key_url": "https://platform.stepfun.com/interface-key", "icon": "stepfun"},
    {"id": "«KEY_MASKED»", "name": "«KEY_MASKED» 本地网关（免费额度）", "short": "本地网关", "base_url": "http://127.0.0.1:3425/v1", "key_url": "", "key_hint": "«KEY_MASKED»", "icon": ""},
    {"id": "custom", "name": "自定义站点", "short": "自定义", "base_url": "", "key_url": "", "icon": ""},
]


def list_presets(payload: dict) -> dict:
    """presets.list op：返回站点清单（前端站点下拉数据源）。"""
    return {"ok": True, "presets": PRESETS}
