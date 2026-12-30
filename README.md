# HIAI

[English](README.en.md) · [团队配置](docs/teams.md) · [记忆与汇报](docs/coordination.md) · [能力选人](docs/capabilities.md) · [临时讨论组](docs/discuss.md) · [任务与委派](docs/tasks.md) · [工作台](docs/workbench.md) · [MITNC-1.0](LICENSE)

**在同一台电脑上，让 Codex 和 Antigravity 按角色协作。** 用 Rust 编写的 HIAI 为每个项目维护独立的会话目录和收件箱。你可以把正在使用的对话绑定为 `@lead`，让另一个角色负责审查，在命令行或浏览器里跟进回复。

![HIAI 工作台的示例研发组和写作组，亮点表示角色，飞光显示消息方向](docs/images/hiai-gravity.png)

*演示使用虚构团队。移入云团查看成员，点击亮点进入对话。中央黑洞代表操作者。*

## 运行第一个工作台

当前支持重点是 **Windows x64**。需要 Git、Rust 1.89 或更高版本、MSVC C++ 构建工具和 Windows SDK。浏览界面无需调用模型。要启用某个宿主，请先在本机安装并登录对应的 Codex 或 Antigravity 客户端。

在 PowerShell 中运行以下命令。

```powershell
git clone https://github.com/UnitTurn/HIAI.git
Set-Location HIAI
cargo build --release --locked
$hiai = (Resolve-Path .\target\release\hiai.exe).Path
& $hiai ui --all
```

浏览器打开后，选择「新建项目」或「接入已有项目」。首次使用可选[研发模板](templates/default-team.toml)或[写作模板](templates/writing-team.toml)。保持终端运行，按 `Ctrl+C` 停止服务。构建完成后也可以双击 [HIAI-Studio.cmd](HIAI-Studio.cmd)。

| 角色方式 | 适合的任务 | 行为 |
| --- | --- | --- |
| 绑定已有会话 | 沿用原来的项目上下文 | 从本项目已登记的会话中选择，保留原有历史 |
| 新建桌面版会话 | 让团队出现在桌面应用中 | 在对应客户端核对项目名称和目录，再建立会话 |
| 托管 | 讨论、写作、审阅提供的材料 | 使用独立会话按需处理文本，默认不授予文件修改或命令执行权限 |

启动团队、握手及向模型发送任务可能消耗模型额度。先检查模板中的角色、宿主和职责。

## 用命令行组队

在完成构建的 PowerShell 窗口中停止工作台，或在新窗口中将 `$hiai` 设为程序的绝对路径。切换到你要协作的项目。若已有可信的 `team.toml`，跳过 `team init`。

```powershell
Set-Location C:\work\example
& $hiai team init
& $hiai team up --dry-run
```

检查输出后再启动。下面的命令使用默认研发模板。

```powershell
& $hiai team up
& $hiai team status
& $hiai ask '@review' '请根据以下验收条件列出两个遗漏场景：离线保存，重连后按序送达。'
```

在已登记的原会话里运行 `hiai team bind '@lead'` 可以将自己绑定为负责人。要让新项目里的原会话自动登记和接收通知，请先阅读[用户级钩子的安装、信任与撤销](docs/global-hooks.md)。钩子按用户安装一次，每个项目用 `hiai init` 单独接入。宿主决定何时处理通知。

**休眠的 Codex 原会话可以直接收信。** 需要对方处理时，HIAI 会尝试唤醒可核实的本机原线程，保留历史和角色。已在执行任务的线程继续使用当前轮次引导或钩子。唤醒可能消耗模型额度，也可能需要你回到原会话确认操作。

## 接手任务时从哪里开始

例如，团队已经确认了一个接口约定。把结论和来源记到项目里，接手人就能在任务上下文中看到它。仅供一个角色参考的清单可以放在角色范围内，某个交付项的临时约定可以放在任务范围内。成员自己决定保存什么。HIAI 不会把整段原会话自动复制到共享记忆。

从工作台的项目详情打开「协作记忆」，可以查看共享记忆、任务上下文、分层汇报和协作事件。工作台使用本机操作员身份，部分仅限原会话查看的资料不会在这里显示。

使用命令行时，在项目目录中用已绑定的原会话查看自己的任务，选一个有权访问的任务 ID。

```powershell
& $hiai memory list --scope project
& $hiai task mine
$taskId = Read-Host '任务 ID'
& $hiai task context $taskId --budget 1600
& $hiai coord reports $taskId
& $hiai coord reports --pending
```

- **获取背景。** 默认预算为 2400 个字符，可设为 1 到 8000。标题、正文和来源合计，按 Unicode 标量计数。若显示内容不完整，保留原查询位置，扩大预算或分别翻阅记忆与汇报。不要把一次截断的读取当成已读完。
- **汇报进度。** 实施人静默记录进展。遇到阻塞或需要决定时，直接验收人可以答复。负责人可以选取子项材料，整理成本层的交付摘要。正式交付仍须提交和验收。
- **等待变更。** 需要持续关注的工具可以用 `hiai coord events` 读取有权查看的变更，处理完一页再保存 `next_after`。下次带上 `--after` 和 `--wait`，有事件时立即返回。不要用反复发问来获取进度。

[共享记忆与分层协作](docs/coordination.md) · [命令和结构化输入](docs/coord-cli.md) · [工作台](docs/workbench.md)

## 先找合适的成员，再决定是否开会

在工作台的项目详情或协作台打开「讨论与能力」。通过能力卡声明技能、可用性与并发容量。当前项目已有绑定时，可以直接维护能力卡，无需为了增添技能重建会话。

- **按技能选人。** 输入必要技能，查看哪些桌面角色符合要求、哪些已满载以及推荐理由。实际派工会重新检查资格。没有合适的人选时，可以调整条件或明确指定角色。
- **临时讨论。** 围绕一个问题邀请同伴。普通发言默认静默，明确征询时才通知目标。成员可按个人阅读位置查看更新。主持人可保留结论、分歧和下一步，结束讨论。
- **形成交付。** 讨论可以关联任务。需要实际执行或移交时，继续使用正式任务和验收流程。不会因为讨论中提到某位成员就自动派给他。

在已登记的团队项目目录里，可先做一次无副作用的查询。示例按已声明的 `rust` 技能找人。

```powershell
& $hiai capability list
'{"op":"pick","skills":["rust"],"count":1}' | & $hiai capability apply -
& $hiai discuss list
```

自动选择和讨论针对已绑定的桌面原会话。需要托管执行时，请按原任务流程明确指定角色。[匹配与负载](docs/capabilities.md) · [讨论与增量阅读](docs/discuss.md) · [设计参考](docs/agents-sdk-notes.md)

全局后台升级后，已登记项目中绑定有效的 `@lead` 可用 `hiai inbox --silent --peek` 查看[本版新增能力](docs/release-notices.md)。说明只写入一次，不唤醒模型。

## 让成员独立负责一项交付

在已登记、已启动的团队中，从工作台的项目详情打开任务面板。写清目标、验收条件，指定一位成员。成员可以在自己的原会话中拆分任务、选同伴并行处理、验收子任务和汇总证据。审查发现问题时，可直接退回实施人返工。

![任务工作台的合成示例，开发者正邀请审查员接手一个已解除依赖的子任务](docs/images/hiai-tasks.png)

| 意图 | 谁负责下一步 |
| --- | --- |
| 只需同伴建议 | 用 `hiai ask` 咨询，提问者继续处理 |
| 需要同伴独立交付一个结果 | 委派子任务。调用方仍负责父任务，执行者独立完成子项 |
| 需要下一位主导同一任务 | 发起移交。接手人确认后取得控制权，可以继续移交 |

在原会话中可用以下命令查看当前职责。

```powershell
& $hiai task mine
& $hiai task list
& $hiai task --help
```

每次变更都有操作键，修改已有任务还要核对版本。遇到通知超时请先看任务状态，避免重新创建。任务分配可能唤醒桌面角色或触发托管模型调用。[任务规则](docs/tasks.md) · [命令行示例](docs/task-cli.md) · [托管执行边界](docs/task-managed.md)

托管角色需要启动独立后台。可在用户目录下的 `.hiai-user/task-limits.toml` 调整任务调用限额。要暂停新的托管任务调用，可将 `per_project_24h` 设为 `0`。原会话仍可办理任务。

## 关闭工作台后继续工作

在全局工作台的「项目库」中点击「启动后台」，或运行 `hiai daemon start`。多个工作台共用同一个后台。关闭网页和工作台后，后台仍会处理可恢复的通知和已启用的运维巡检。运行 `hiai daemon status` 查看状态，`hiai daemon stop` 停止独立后台。[登录自启和升级交接](docs/daemon.md)

发送端暂时无法通知桌面会话时，HIAI 对确认尚未提交的通知自动重试，继续使用原消息 ID。若显示「结果待确认」，请先核对回执，避免重复发送。[了解恢复条件](docs/messaging.md#桌面推送自动恢复)

## 查看桌面原会话用量

在「项目库」选择项目并点击「桌面用量」，或在项目目录运行 `hiai usage --hours 24`。可按角色、宿主和模型查看调用、Token、缓存占比和参考费用。所有时段都以当前角色绑定为界。原会话中的人工操作也会计入。

Codex 按独立响应 ID 计次，AGY 按已完成的模型步骤计次。费用为已计价部分的参考值，未匹配单价的模型会标为「无定价」。[采集范围、计价和隐私](docs/usage.md)

## 比较角色参与度与工作负载

在桌面用量中查看各角色的调用、Token 构成、可确认轮次、活跃时段和协作对象。成员加入时间不同时，切到「全员绑定后」比较相同的时段。对比输入缓存、输出量和每轮调用有助于区分长上下文开销与连续执行。用量无法直接说明交付质量或实际工时。

`hiai usage --hours 24` 同时返回 `workload.window` 和 `workload.common`。角色间的消息统计只看当前绑定双方的 HIAI 通信，不含直接在宿主中交办的任务。多根目录项目有明确的覆盖标记，核验通过后按绑定的原会话统计。[指标和口径](docs/workload.md) · [覆盖与归属](docs/usage-coverage.md)

## 只记录进度，或查看通信统计

工作台的消息输入区可以选择消息类型。只想留条记录时，选「知会」「进度」或「确认」。这些消息不会启动模型，原会话可主动查阅。点「通信统计」查看项目及角色明细。

```powershell
& $hiai send '@lead' '回归测试已完成。' --kind progress --key regression-42
& $hiai inbox --silent --peek
& $hiai stats --hours 24
```

统计只包含 0.8 起新采集的数据。一次宿主请求可能涉及多次推理，底层调用次数和 Token 以宿主实际报告为准。[了解分类和统计口径](docs/messaging.md#消息分类与静默收件箱)

## 只在出现异常时通知运维

在已绑定运维桌面会话的项目里运行 `hiai health enable --to '@ops'`。独立后台每小时检查已登记项目，并在发生投递异常时提前确认。短暂故障恢复时不唤醒模型。新增或加重的持续故障会合并成一条告警，发给启用时绑定的运维会话。仅运行全局工作台时保留每小时巡检。

用 `hiai health check` 只读试查，用 `hiai health status` 查看最近结果和下次时间。[巡检范围、收件与暂停](docs/health.md)

## 看板与隐私

独立看板只展示匿名成员和通信方向。用 `& $hiai board --port 17472 --fps 60 --no-open` 启动后，将终端给出的完整链接交给本机的网页壁纸工具。每条有效通信都会增加一份拉力，拉力每小时保留 90%。[查看动效和壁纸设置](docs/workbench.md)

管理端和看板均只监听本机。**完整链接含访问凭据，请勿分享。** 项目消息以明文保存在 `.hiai/mail.sqlite3`。发送给模型的内容仍可能由相应服务商处理。提交代码或问题报告前，请阅读[隐私与安全边界](SECURITY.md)。

## 开发与许可

[架构](docs/architecture.md) · [版本路线图](docs/roadmap.md) · [角色型与功能型 Agent 产品规划](docs/agent-modes.md) · [参与开发与测试](CONTRIBUTING.md) · [版本说明](CHANGELOG.md)

HIAI 的项目内消息、钩子和先落库后通知的设计参考了 [HCOM](https://github.com/aannoo/hcom)。本项目独立实现，无需安装 HCOM。

本项目使用 [MIT + NO CLAUDE License（MITNC-1.0）](LICENSE)，属于源码可见软件。第 2 节排除 Anthropic, PBC 及其中定义的其他被排除方。该许可与标准 MIT 的授权范围不同，不符合 OSI 开源定义。第三方依赖遵循各自的许可。
