# failure-fixes — pptx-replicate

每条必须带 `case_id`，否则不能进入回归。全部来自一次真实交付（38 页课件，174.7 MB）。

| case_id | 现象 | 根因 | 修正 | 是否生效 |
|---|---|---|---|---|
| c2 | 正则数动画得 277，COM 数得 144，看起来「动画丢了一半」 | 数的是 `p:anim/p:set` 节点，一个效果条可含多个节点 | 口径统一为 `presetClass=` 出现次数 | 生效：逐页与 `inv.json` 完全一致，差异页 `[]` |
| c3 | 复制件 34 页整体变暗，逐页像素只零星几页异常 | `InsertFromFile` 把目标母版 `<p:bg>` 换成源某页的暗红图片，跟随母版的页一起变 | 母版 `<p:bg>` 改回 `srgbClr FFFFFF` + 38 页 `followMasterBackground="1"` | 生效：s2 830→0、s9 66016→0、s34 2379→0 |
| c3 | 用 COM `Background.Fill.UserPicture()` 装回页面背景，差 1 px | 该 API 按拉伸填充处理 | 纯 XML：新增 media part + rels `rId` + `<p:bg><a:blipFill><a:stretch><a:fillRect/>` | 生效：s3 839→0、s38 119497→0 |
| c4 | 逐页 `InsertFromFile` 循环，`ok=13 bad=25` | 每页 ~5 s，38 页超 2 min 被 K502 杀 | 改 `InsertFromFile(src, 0, 1, n)` 一次区间插入 | 生效：5.0 s 搬全 38 页 |
| c5 | `board.py eval` 返回 K502 并留看板锁 | 三个 COM 校验器合计 >2 min | 只挂纯 XML 的 `xmlverify.py`；锁按 PID 杀后再删 | 生效 |
| c4 | 采信「38 页全零差异」不成立，s37 有 18985 px | 本机缺 `汉仪糯米团W`（该字体仅此页 8 次） | 对称性实验证伪：源自身换字体后 20379 px，12 种本机字体均更差 | 生效：归因为环境，降级为 manual check |
| c1 | 静态解 OLE 容器失败，熵 8.00 | WPS 安全文档容器，非 zip | 只走 COM 打开，`ReadOnly=-1` | 生效 |
| c1 | `HasTextFrame` 数文字漏第 37 页 | 文字在 `组合 6` 内 | 递归 `GroupItems` | 生效 |
