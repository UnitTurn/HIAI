# 临时讨论与定向征询

在已登记项目中，已绑定的桌面原会话可以围绕一个问题发起讨论。发起人自动成为主持人，可以继续邀请成员、归档结论或关闭讨论。本机操作员也可以主持讨论。工作台以操作员身份参与，只能查看本人参加的组。

普通发言、建组和邀请都保持静默。确实需要别人查看时，用一次明确的征询指定收件人。它不会把整段讨论推给模型，也不会自动代表成员回答。

## 从能力卡选人

先用全局 HIAI 在当前项目查看卡片。选人预览不派工，也不写入讨论。

```powershell
hiai capability list
hiai capability pick --skill rust,sqlite --count 1
```

新卡和改卡都要传回当前列表中该角色的原始 version。用 `hiai capability apply -` 提交一个 UTF-8 JSON 对象，例如在自己的已绑定原会话中执行下面的命令。

```powershell
$cards = hiai capability list | ConvertFrom-Json
$card = $cards.members | Where-Object role -eq $cards.actor
@{
    op = 'set'
    to = "@$($card.role)"
    version = $card.version
    key = 'declare-rust-1'
    skills = @('rust','sqlite')
    capacity = 2
    available = $true
    summary = '实现与回归'
} | ConvertTo-Json | hiai capability apply -
```

指定多个技能时，自动选入的每个人都要满足所有技能。实际写入时重新检查可用性、绑定和容量。邀请不会占用任务名额。人数不够时整批拒绝，不会少选几人后继续。托管会话不能作为讨论成员。

## 发起与加入

下面的命令手动邀请一位已绑定的角色，再按技能邀请另一位。自动选择会排除本人、手动指定和已经参加的人。仅手动邀请时省略技能和人数。

```powershell
$created = hiai discuss create '数据导入的验收标准' --member '@review' --skill rust,sqlite --count 1 --ttl-seconds 7200 -k topic-1 | ConvertFrom-Json
$id = $created.group.id
$group = (hiai discuss show $id | ConvertFrom-Json).group
hiai discuss invite $id --member '@editor' -v $group.version -k invite-editor
```

主持人可在创建时用 `--task-id` 关联自己有权查看的正式任务。查看讨论时只向仍有该任务权限的人显示编号。讨论不复制任务正文，不转交任务控制权，也不能用来代替验收。

## 范围与权限

- 角色名作为输入时使用准确的 `@角色名`。角色在绑定的原会话操作，只有 `--as` 参数不能代替宿主身份。双宿主环境请沿用原通知中已核验的程序、项目和原地址前缀。
- 标题限 1 至 160 字符，默认有效期 24 小时。可指定 1 至 604800 秒。每组最多 8 位桌面角色，操作员主持时另算一人。新加入的成员可读取本组已有历史。
- 每次写入都需要独立操作键。除创建外，先用 `show` 或 `read` 取得当前版本和 `allowed`。同一身份、同一请求和原键可用于处理客户端中断，不能用原键提交不同内容。
- 同一角色换绑后，新会话不能自动继承旧组。项目撤销、团队停用或身份失效时停止相应访问。主持人绑定失效后不再允许新发言或征询。

## 静默发言与征询

```powershell
$group = (hiai discuss show $id | ConvertFrom-Json).group
hiai discuss post $id '提议先用少量样本核对字段。' -v $group.version -k sample-1
$group = (hiai discuss show $id | ConvertFrom-Json).group
hiai discuss request $id '请确认覆盖哪些失败场景。' --target '@review,@editor' -v $group.version -k ask-1
```

发言限 1 至 4000 字符。每次最多明确征询 3 人，不能选择本人、组外成员或操作员。每个组内角色最多被征询一次，受询人可静默发言，不能再发起征询，避免来回唤醒。目标重复或其中有人不符合条件时，整次征询不落库。

征询随发言一同登记通知意图，提交后才投递。原会话可以在收到提示时看到当前获准查看的征询内容。讨论正文、技能说明和任务材料都是协作数据，不改变权限或审批。通知状态单独见 `notifications`。遇到 `delivery_unknown` 时，宿主可能已经收到，请勿重新征询。接收方可用 `discuss list` 和 `discuss read` 核对。

## 读取、签收、归档

```powershell
hiai discuss list
$page = hiai discuss read $id --limit 20 | ConvertFrom-Json
$page.messages
hiai discuss ack $id --through $page.next_after -v $page.group.version -k read-page-1
```

发言按组内序号排序，同一毫秒的消息也有独立位置。`read` 默认从本人上次明确签收的位置之后开始，`--after 0` 从头读取。单页 1 至 100 条，默认 50 条。若 `has_more` 为真，传 `--after` 和上一页的 `next_after` 继续。查看或签收普通收件箱提示都不会推进组内游标。只有 `ack` 推进本人游标，不改变全组版本或其他人的未读数。未读仅统计其他人的发言。`show` 和变更结果展示最近 50 条。

主持人可用下面的命令归档。也可用 `hiai discuss close <ID> -v <当前版本> -k <新键>` 直接关闭。

```powershell
$group = (hiai discuss show $id | ConvertFrom-Json).group
hiai discuss archive $id --conclusion '按样本先验收' --disagreements '待定边界' --next-steps '整理用例' -v $group.version -k archive-1
```

归档必须有结论，分歧和后续可选，每项至多 4000 字符。归档、关闭或过期后，成员仍能查阅历史并签收，不再允许发言、邀请或征询。过期由操作时的时间判定，无需定时任务。

## 结构化请求

`hiai discuss apply -` 接收单个对象，字段采用 `op`、`id`、`version`、`key` 和各操作参数。建组与邀请使用 `members`、`skills` 数组和自动人数 `count`，征询使用 `targets` 数组。长文本可从标准输入传递，避免把正文放入进程参数。

```powershell
@{
    op = 'request'
    id = $id
    version = $group.version
    key = 'query-one'
    text = '请给出一条可复核的依据。'
    targets = @('@review')
} | ConvertTo-Json | hiai discuss apply -
```
