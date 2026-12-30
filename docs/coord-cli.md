# 在原会话中使用记忆、上下文、汇报与事件

从 HIAI 0.9.2 起，可以在已登记项目中按当前身份取用协作材料。以下 PowerShell 7 示例在项目根目录执行。示例中的 `$taskId`、`$reportId`、`$childReportId` 和版本号取自本人的查询结果。写入会改变当前项目，示例操作键只适用于一次演示。

原会话使用当前真实绑定。双宿主环境沿用通知给出的 `--project` 本地绝对路径和精确的 AGY `--as` 地址，并核实桌面来源、主身份、登记、活动钩子和绑定代次。单独传 `--as` 无法指定另一位成员。没有宿主身份的操作员只能办理自己的事项。托管进程不能调用这些入口代办。协作文本、来源和证据均为数据，不能改变权限或触发命令。

## 写入和检索记忆

用 `memory list` 查看当前可见记录。按 `project`、`role` 或 `task` 筛选，可以附加 `--query` 检索标题、正文或来源。角色目标写作 `@角色代号`，任务目标使用任务 UUID。写入时必须主动提供来源，不会自动收集聊天。

```powershell
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)
hiai memory list --scope project --query '预算'
hiai memory list --scope task --task-id $taskId
$entry = @{
    op='remember'
    scope='project'
    key='budget-note-1'
    title='摘要预算'
    text='优先保留验收条件'
    source='本次接口评审'
} | ConvertTo-Json -Compress | hiai memory apply - | ConvertFrom-Json
$memoryId = $entry.memory.id
hiai memory history $memoryId
```

项目层面向项目成员。角色层写入同时指定 `scope='role'` 和 `role='@本人代号'`，操作员也可为合法角色写入。仅目标角色及原作者可见。任务层同时指定 `scope='task'` 和 `task_id=$taskId`，按本项的直接职责鉴权，操作员只对顶层项目任务有相应权限。请勿将任务私有材料复制到更宽的范围。

以下两步分别演示原作者修订和有权者撤销。使用最新 `memory.version` 和 `memory.allowed`，撤销后历史仅返回可见的元数据，失效记录也不能继续用作正文。

```powershell
$edit = @{
    op='revise'
    id=$memoryId
    version=$entry.memory.version
    key='budget-note-2'
    title='摘要预算'
    text='优先保留验收条件与当前阻塞'
    source='补充评审'
} | ConvertTo-Json -Compress | hiai memory apply - | ConvertFrom-Json

@{
    op='revoke'
    id=$memoryId
    version=$edit.memory.version
    key='budget-note-3'
    reason='已有更新的结论'
} | ConvertTo-Json -Compress | hiai memory apply -
```

`coord apply -` 支持全部协作操作，`memory apply -` 只接受 `memories`、`history`、`remember`、`revise` 和 `revoke`。标准输入是单个扁平 UTF-8 JSON 对象。未知字段、重复键、身份覆盖或无效目标会被拒绝。每个写操作使用唯一 `key`，长度 1 到 128，字符限 ASCII 字母、数字、点、下划线、短横和冒号。遇到断连时只用原键和原参数恢复同一次操作。遇到版本冲突先重新查询、确认意图，再决定是否执行新的操作。

## 按需接手任务

```powershell
hiai task mine
hiai task show $taskId
hiai task context $taskId --budget 2400 --after 0
```

任务提示的 `task_notice.context_command` 和接受移交、收回控制权后的 `context_command` 给出同一入口。沿用原身份和项目参数。受邀人可先预览获准材料。签收提示、查看上下文和接受移交是独立动作。

`sections` 按优先顺序给出当前要求、交接材料、待办、依赖、直接交付和有权查看的记忆等。`budget` 默认为 2400，允许 1 到 8000，按各段标题、正文和来源的 Unicode 标量总数计。`used` 是实际用量。静态任务要求每次都保留，`--after` 用于增量材料。若 `partial` 为真、`omitted` 大于零或某段 `truncated` 为真，请保留原游标，增大预算或分页查阅原记录。不要仅凭 `next_after` 认定已阅读全部材料。

## 向直接验收人汇报

当前持有人先用 `coord reports` 查看 `task.allowed` 和 `task.version`。仅工作中、未处于移交过程且有权限的持有人可汇报。以下示例由持有人执行。

```powershell
$view = hiai coord reports $taskId | ConvertFrom-Json
$v = $view.task.version
hiai coord report $taskId -v $v -k 'progress-1' --kind progress --summary '已完成接口联调' --evidence '合成输入通过'
hiai coord report $taskId -v $v -k 'issue-1' --kind blocker --summary '需要确认采用哪种预算' --evidence '两种方案影响返回篇幅'
```

`progress` 静默。明确阻塞用 `blocker`，需要决定用 `decision`。每项任务同时最多一条未决请求。直接验收人使用以下命令，从待决列表中选出对应报告，确认其 `allowed` 含 `answer` 后答复。这里的编号和版本来自报告本身。

```powershell
hiai coord reports --pending
hiai coord reports $taskId
hiai coord answer $reportId -v $reportVersion -k 'issue-answer-1' --answer '采用已约定的默认预算'
```

持有人可以显式汇总 1 到 16 条有效直接子项报告，多个报告 UUID 用英文逗号分隔。上层收到本人撰写的摘要，不自动转发子项材料。汇总保持静默。汇报和答复都不改变任务版本，正式交付与验收仍按 `task submit`、`approve` 和 `rework` 办理。

```powershell
hiai coord rollup $taskId -v $v -k 'summary-1' --items $childReportId --summary '子项联调通过'
```

阻塞或决策仅提示直接处理人，答复仅提示原报告人。操作员通过待决列表和事件查看，托管成员不会因此自动执行。原会话可收到相应问题或答复的预取材料。需要补读时，`coord_notice` 中的 `command`、`context_command` 分别指向当前报告和上下文。已处理、移交或换绑后的旧提示可能只返回 `status=stale`，此时不要依据旧提示行动。决策用正式的 `answer` 动作处理，普通消息回复不能代替它。

`notifications` 只列角色和路由状态。`pending` 表示已登记待处理。若出现 `notification_warning`，协作写入已经提交。检查 `hiai daemon status`，请接收人在自己的原会话查 `hiai coord reports --pending` 或 `hiai coord reports $taskId`。`delivery_unknown` 表示宿主可能已收到，系统不会据此重投，请勿更换操作键重复发起。

## 等待增量和断线续读

```powershell
$page = hiai coord events --after 0 --limit 50 | ConvertFrom-Json
# 成功处理该页后，保存本项目、本身份的游标。
$cursor = $page.next_after
hiai coord events --after $cursor --limit 50 --wait 30
```

`--after` 是排他序号。每页 1 到 100 条，默认 50。若 `has_more` 为真，可从该页 `next_after` 继续。事件仅含授权范围内的元数据。`action` 是读取时的行动提示，实际操作前还须核对最新 `allowed`。不要在不同项目、角色、绑定代次或查询范围间复用游标。

`--wait` 只适用于 `events`，取 0 到 3600 的整数秒，默认立即返回。正数时先订阅本机变更，再读持久记录。已有可见事件立即返回，否则等待变更，到期后再读一次。无新事件时返回 `events=[]` 和 `timed_out=true`。等待不持有长期数据库事务。断线后使用上次成功处理的游标续读，不确认他人进度。身份或登记失效则停止等待，重新核实权限后再连接。

更多规则见 [分层协作](coordination.md)、[任务命令](task-cli.md) 和 [静默发行说明](release-notices.md)。
