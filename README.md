# HIAI

[English](README.en.md) · [设计取舍](docs/architecture.md) · [验证记录](docs/verification.md) · [路线图](docs/roadmap.md)

HIAI 是一个面向本机 Codex 和 Antigravity 的 Rust 工具。保留人正在使用的桌面对话。把执行和审查交给单次启动的 CLI，在各自的 Git 工作区完成，用报告和补丁交接。

当前为 `0.10.0-alpha.2`，重构代号 `v2-slim`。这是一次不兼容的重构。旧版项目数据不会自动载入。源码按 [MITNC-1.0](LICENSE) 提供。

## 开始

Windows 桌面环境需要 Git 及准备使用的宿主。先在相应 CLI 中完成登录。工作台绑定桌面会话是可选操作，派工无需预先组队。

```powershell
hiai ui
```

在「登记项目」填写已有 Git 仓库根目录，选择项目后可派工、审查、发信和查看用量。关掉浏览器不会撤销已经发出的请求。在命令窗口按 Ctrl+C 可关闭工作台服务。只有只读看板需要作为壁纸时才长期运行。

也可以在已有提交的 Git 仓库中用 PowerShell 完成相同步骤。

```powershell
hiai init 示例
$job = hiai run codex '为字符串解析器补充空值分支，运行相关测试。' | ConvertFrom-Json
$job.result.summary
hiai show $job.id
```

若 `state` 为 `ok` 且有补丁，交给另一个干净的工作区审查。审查前后比较变更。审查副本产生的额外编辑不会进入执行补丁。

```powershell
$review = hiai run agy '检查空值行为和潜在回归。' --review --of $job.id | ConvertFrom-Json
$review.result
```

如需返工，传入执行编号即可。新工作区还原基线和已保存补丁，修改后仍输出相对原基线的完整差异。无需先应用旧补丁。

```powershell
$revision = hiai run codex '补上审查发现的缺失场景并运行相关测试。' --of $job.id | ConvertFrom-Json
hiai show $revision.id
```

看过差异与结论，决定采纳后只应用最终版本。若没有返工，可用 `$job.id`。它不会自动提交或推送。

```powershell
hiai apply $revision.id
git diff
git status --short
```

- 执行从当前 `HEAD` 开始，未提交的工作区文件不会传入。多个任务可以并行。遇到冲突时保留原目录及已记录的补丁。
- `--review` 不带 `--of` 时审查当前提交。带 `--of` 时使用原始基线与对应补丁。48 KiB 内的 UTF-8 补丁同时随提示提供。
- 命令行可用 `-` 从标准输入读目标或正文。单次模型进程默认超时 900 秒，可用 `--timeout` 调整。
- 两种 CLI 都只启动一轮。Codex 使用 `--ephemeral`。AGY 使用独立进程，每次创建新对话，宿主可能自行保存会话历史。HIAI 不恢复旧上下文。
- `log` 返回近 100 条记录，`show` 读取原目标、报告和补丁。`usage` 汇总已知用量，同时增量读取当前绑定的桌面计量记录。

## 交付与异常处理

- `hiai run codex '目标' --model 模型名` 或 `hiai run agy '目标' --model 模型名` 明确选择宿主模型。用量表优先采用宿主报告，只有请求名时会标注「指定」。Codex 缺少缓存字段时显示可能费用区间。缺少模型名或费率时不估价。
- Rust 执行任务可显式加 `--cargo-cache`。每个项目独立复用用户资料目录下的编译产物。缓存正在使用时，并行任务改用各自目录。仅在可信仓库启用。启用后只把本项目编译产物子目录作为额外工作目录交给 CLI，宿主继续执行权限检查。审查任务不可用此选项。
- `hiai export 任务编号 .\work.patch` 导出原始 Git 补丁，支持二进制差异，不覆盖已有文件。工作台也可下载。`show` 仅用作文本预览。
- 支持外围 JSON 代码块和缺失的列表字段，并标记缺项。报告为空、模型进程中断或报告无效时保留已收集的差异。可以导出、审查和返工。只有执行成功的补丁才能直接应用。
- `hiai recover 任务编号` 按指定编号手动收尾。它会拒绝运行中的进程，核对目录和 Git 仓库，先保存未验收差异再移除临时工作区。异常路径和额外的审查改动会留在现场。先保留需要的忽略文件，补丁仅覆盖 Git 可见改动。

## 桌面对话

在需要保留的桌面对话中执行绑定，或在工作台填写它的 UUID。一个地址对应一个实际会话。不同项目可使用相同名称。

```powershell
hiai --project 示例 bind lead codex
hiai projects
hiai --project 示例 send '@lead' '改动已经整理好，请查看。'
hiai send '另一个项目/@lead' '请核对约定的接口。'
hiai --project 示例 unbind lead
```

| 用途 | Codex | AGY |
|---|---|---|
| 现有桌面对话 | `codex queue` | 桌面 `agentapi send-message` |
| 单次执行或审查 | `codex exec --ephemeral` | `agy --no-server` |

本机项目间直接通信，不设白名单、角色层级和中转审批。双宿主同时具有已绑定身份时，用 `--from codex` 或 `--from agy` 选择发件宿主。没有绑定身份的普通本机操作显示为「本机」。宿主和操作系统的权限仍然有效。

需要立即拿到结果时用同步的 `run`。桌面消息用于留言，Codex 忙时按[宿主排队规则](https://learn.chatgpt.com/docs/prompting)等到下一轮。桌面回执只表明宿主入队或接收，不能证明模型已读。没有备用投递、强制插话、后台重发或自动唤醒。收件方不在线时，Codex 可能留到下次处理队列时才会显示消息。原生接口会把短消息作为命令参数传入，请勿发送密钥。

## 记录、用量和看板

每个请求先写入本机账本，再调用宿主。需要幂等时先生成 UUID，传给 `send` 或 `run` 的 `--key`。同一编号与内容再次提交时返回原记录，新编号表示新请求。

| 状态 | 含义 |
|---|---|
| `running` | 已发起，尚无结束记录。进程意外退出也会保留此标记 |
| `ok` | 桌面宿主回执匹配，或短任务已返回有效报告。仍需阅读报告判断业务结论 |
| `failed` | 发起失败、运行异常或报告无效 |
| `uncertain` | 发信后缺少可确认的宿主回执，先核实原会话 |

用量按项目、宿主、用途和模型汇总。桌面从绑定时的文件末尾开始，按 Codex 响应 ID、AGY 已完成模型步骤去重。短任务使用宿主终态报告。部分 CLI 不提供实际调用次数或模型名，未知项留空。Codex 原始输入包含缓存，AGY 缓存单列。费用按已知参考费率或本地 `usage-rates.toml` 估算，不跨单位累加。

```powershell
hiai board --port 17472 --fps 60 --no-open
```

看板仅提供匿名项目与活动，不提供工作台操作。未登记项目时只显示中心场景。固定端口沿用本机看板凭据，工作台每次生成新的本机链接。保管好登录链接。

本机状态默认位于 `%USERPROFILE%\.hiai-user\slim.sqlite3`，可用绝对路径 `HIAI_HOME` 指向独立目录。目标、消息、补丁和用量均可能含私人信息，见 [数据边界](SECURITY.md)。

## 从源码构建

```powershell
cargo build --release --locked
.\target\release\hiai.exe --help
```

仓库根目录的 `HIAI-Studio.cmd` 和 `HIAI-Board.cmd` 可启动本机编译版本。构建和测试方法见 [开发说明](CONTRIBUTING.md)。
