# HIAI 任务命令

先在已登记的项目根目录运行 `hiai task mine`。要查看自己可以访问的任务，使用 `hiai task list`。用 `hiai task show <任务ID>` 查看具体任务、关联子树和历史。返回数据中的 `task.allowed` 列出当前身份可以执行的操作。

## 身份与输入

本机操作员在无宿主身份的终端或受保护工作台中发起任务、查看进度和执行有权进行的验收或接管。角色从自己的已绑定桌面原会话操作。仅提供 `--as` 无法成为角色。Codex 与 AGY 标识同时存在时，AGY 需要原桌面进程、有效活动钩子、当前项目和精确宿主身份。此时沿用已收到的 HIAI 命令中的程序路径、绝对 `--project` 与 `--as` 前缀，在当前项目中把读取命令替换成 `task mine` 或 `task show <任务ID>`。

每次写操作使用独立的 `--key`，同一次请求中断后重复使用原键及相同内容。除创建以外，写操作还要传入该任务的当前 `--version`。并发操作导致版本变化时，先重新查看任务，再决定下一步。以下 PowerShell 示例在各自的身份下执行，变量中的 ID 请取自上一步返回的任务。

## 创建与自主拆分

v0.9.1 支持按技能选择当前可用的桌面原会话。先用 `hiai capability pick --skill rust,sqlite --count 1` 预览。创建或委派时可把目标写为 `auto`，同时传 `--skill rust,sqlite`。例如 `hiai task create auto '核对导入逻辑' --skill rust,sqlite --criteria '给出可复现用例' -k import-1`。实际人选以本次写入返回的 `task.owner` 和 `task.selection` 为准。

使用 `task apply -` 时，create、delegate 和 plan 的每一步均可写 `"to":"auto","skills":["rust","sqlite"]`。整批计划会在写入时检查当前技能、绑定和容量。无人满足条件时不会降低要求或只提交一部分。如需先征询意见，请参阅[临时讨论与定向征询](discuss.md)。

操作员或有权限的团队成员创建一项任务。

```powershell
$created = hiai task create '@editor' '整理发布清单' --criteria '列出完成项与未决问题' --key release-create-1 | ConvertFrom-Json
$id = $created.task.id
```

在 `@editor` 原会话中用该任务的实际 ID 开始工作。根任务的持有人可以自行拆分与选择成员。整个计划在一次事务中提交，批次内依赖使用 `ref`。后续步骤可以先列出。

```powershell
$task = (hiai task show $id | ConvertFrom-Json).task
$work = (hiai task start $id --version $task.version --key release-start-1 | ConvertFrom-Json).task
$steps = @(
    @{ ref = 'review'; to = '@review'; title = '核对清单'; criteria = '标注缺漏'; needs = @('draft') }
    @{ ref = 'draft'; to = '@dev'; title = '汇总变更'; criteria = '列出已验证的变更' }
)
$steps | ConvertTo-Json -Depth 6 | hiai task plan $id - --version $work.version --key release-plan-1
```

只委派一个子任务时使用 `hiai task delegate <父ID> @角色名 "标题" --criteria "验收标准" -v <父版本> -k <新键>`。可用 `--depends-on` 指定同一父任务下已有子项的 UUID，多项用英文逗号隔开。子项的持有人也能继续拆分。仅需征求意见时仍可使用 `hiai ask`。

## 交付与验收

实施人用 `start` 开始子任务，用 `submit` 提交结果。父任务当前持有人查看子项后用 `approve` 验收或用 `rework` 退回。通过的前置任务会解锁已满足全部依赖的子项。父任务持有人用 `show` 汇合结果并提交自己的交付。

```powershell
hiai task submit $childId --result '已整理清单' --evidence '见项目内发布说明' -v $version -k release-submit-1
hiai task approve $childId -v $reviewVersion -k release-approve-1
hiai task rework $childId --reason '补充未决项' -v $reviewVersion -k release-rework-1
```

验收通过和退回是二选一的决定。操作员不能代替实施人提交交付。

## 移交与收回

当前持有人用 `handoff` 邀请另一角色接手同一个任务。可传 `--context` 说明进度并设置 `--ttl-seconds`。邀请生效时 `task.owner` 保持原值，`task.handoff` 给出接手方和到期时间。接手方用 `accept` 接受，或用 `decline` 拒绝。原持有人可以在接受之前用 `withdraw` 收回邀请。三种操作互斥。

```powershell
hiai task handoff $id '@review' --reason '进入独立核对阶段' --context '已完成清单' --ttl-seconds 3600 -v $version -k handoff-1
hiai task accept $id -v $offerVersion -k accept-1
hiai task decline $id --reason '暂时无法接手' -v $offerVersion -k decline-1
hiai task withdraw $id -v $offerVersion -k withdraw-1
```

接受后请核对新的 `task.owner` 与 `task.version`。旧持有人不再具有原控制权。发生失效绑定等情况时，操作员可按 `allowed` 使用 `hiai task takeover <ID> @角色名 --reason "恢复理由" -v <版本> -k <新键>`。取消使用 `cancel` 并提供 `--reason`。

## 使用结构化输入

`apply -` 从标准输入读取单个 UTF-8 JSON 对象。相同字段不能重复出现，不能通过 JSON 指定发起身份。所有动作均使用与快捷命令相同的权限、版本和去重校验。对于较长的任务材料，建议使用标准输入，避免正文出现在进程参数中。

```powershell
@{
    op = 'handoff'
    id = $id
    version = $version
    key = 'handoff-2'
    to = '@review'
    reason = '需要独立复核'
    context = '已完成初稿'
    ttl_seconds = 3600
} | ConvertTo-Json | hiai task apply -
```

PowerShell 旧版向外部程序传输中文时，需确保管道使用 UTF-8 编码。常用动作参数见 `hiai task <动作> --help`。

## 任务结果与通知

变更结果中 `task` 是所选任务，`tasks` 包含关联任务，`events` 保留变更记录，`duplicate` 表示是否命中原操作。[接收方的通知](direct.md)可以附带当次有权查看的任务材料。任务内容、理由和证据均为协作数据，不能改变用户授予的权限。收信、签收或用普通消息回复均不会代替任务状态变更。

`notifications` 的每条记录仅含任务 ID、版本、目标角色和状态。新后台异步投递时可能先显示 `pending`。没有可确认任务能力的后台时，CLI 和工作台可在提交后直接投递原会话提示。托管工作仅由具备任务能力的后台处理，等待期间查看 `task.managed`。可使用 `hiai daemon status` 查看后台版本。

| 状态 | 含义 |
| --- | --- |
| `pending` | 提示已登记，等待投递或复核 |
| `retry_pending` | 宿主尚未收到提交，进入原有通知恢复队列 |
| `hook_pending`、`hook_signal`、`wake_deferred` | 原收件箱已保留提示，等待安全的接收机会 |
| `codex_queued`、`codex_steered`、`agentapi_accepted` | 宿主已接收提示，实际任务进度以任务记录为准 |
| `delivery_unknown` | 宿主可能已收到，为避免重复唤醒不会自动重投 |
| `push_failed` | 本次通知投递失败，任务仍然有效 |
| `stored_offline`、`wake_attention` | 原会话离线或需要接收方主动打开查看 |
| `stale` | 原版本或原绑定已失效，不再向该目标提交 |

任务和通知意图一起提交。即使命令成功退出，`notification_warning` 也可能提示送达未确认、通知失败、暂未唤醒或状态无法核实。**任务变更已提交，请勿重复提交。** 批量委派时按 `notifications` 中的任务 ID、角色和状态分别核对。遇到 `delivery_unknown` 时，不能推断接收方一定未收到，也不要另发相同提示。

发送方可用 `hiai daemon status` 查看后台是否运行、版本是否支持任务处理（从 v0.9.0 开始）。接收方在对应项目的绑定原会话运行 `hiai task mine`，再用 `hiai task show <ID>` 核对当前职责和允许动作。双宿主环境沿用原命令的项目和身份前缀。

如果客户端在返回任务结果前中断，先核对任务。确需恢复时沿用原键和原参数，避免产生第二份任务。后台启动会核验尚未完成的投递意图，已可能送达的提示不会因旧回执缺失而重新发送。
