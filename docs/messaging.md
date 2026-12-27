# 原会话之间的消息与回执

以下示例假设两端已在同一项目中[安装并启用钩子](global-hooks.md)，或各自在原会话中运行过 `hiai whoami`。将 `$hiai` 指向你构建的程序。用 `& $hiai peers` 查看登记状态和未读数。使用角色名时，还需要[启动或绑定团队](teams.md)。

在 Codex 原会话执行以下命令。如果同项目有多个 Antigravity 桌面会话，将示例中的 `agy` 换成 `peers` 显示的完整 `agy:<UUID>` 地址。它会先订阅系统事件，再投递消息，在收到匹配的回复后自行结束。

```powershell
& $hiai ask agy '请独立检查这次改动，给出最值得修复的一项。' --timeout 180
```

对方收到的通知里有原消息的读取命令。应在原会话内执行，按返回的 `reply_command` 回答。通知本身不承载正文，`read` 的 JSON 中 `body` 才是同伴的消息。下面的占位符需换成真实 ID。

```powershell
& $hiai read '<message-id>'
& $hiai reply '<message-id>' '建议补充回复超时后的恢复测试。'
```

如需长文本，可从标准输入传入，避免把正文放进命令行。消息最多 16 KiB，按 UTF-8 字节计。

```powershell
Get-Content -LiteralPath .\summary.md -Raw -Encoding utf8 | & $hiai reply '<message-id>' -
```

反向操作相同。在 Antigravity 原会话执行 `hiai ask codex '…'` 即可。若对方先反问，原请求方会收到 `state=incoming` 和 `continue_command`。用 `reply <反问ID> --resume <原请求ID> '答复'` 即可一边回答、一边继续等原结果，原请求不会重发。

## 原会话常用操作

| 命令 | 效果 |
|---|---|
| `whoami` / `peers` | 显示本会话地址 / 已登记会话。多个同类会话时需使用 `codex:<UUID>`、`agy:<UUID>` 或 `agy-cli:<UUID>`，不会猜测最近一个。 |
| `send agy '消息' --key change-42` | 只投递，不等答复。同一发送方重试相同键和相同内容复用原消息，不重复通知。 |
| `ask codex '问题'` | 自动等候回信。默认 150 秒，可设为 1 到 3600 秒。 |
| `inbox --peek` / `inbox` | 仅预览 / 签收最早的 50 条未读消息。`--all` 查看最近 50 条，包含已读。 |
| `status <消息ID>` | 查看传输、读取、回复状态，不改已读标记。 |
| `--no-push` | 用于原生会话。仅写入收件箱并唤醒等待者，不调用外部原生客户端。托管角色会拒绝此选项。 |
| `uninstall` | 移除本项目的 HIAI 钩子，保留收件箱和其他钩子。 |

## 即时通信的边界

| 情况 | 处理方式 |
|---|---|
| 双方正在用 `ask` 或 `reply --resume` 对话 | 文件系统事件直接唤醒等待中的原进程，按消息 ID 匹配。模型推理时间另外计算。 |
| 已开启钩子的 Codex 活动轮次 | 异步钩子等待系统事件，工具结束后自动补挂。Codex 在当前模型请求或工具调用结束后的安全点接收。停止时有一次未处理消息的补交机会。 |
| 空闲或未挂钩的 Codex | 使用本机 `codex queue --thread` 原生队列。宿主可能延至下一轮处理。HIAI 不会复制或另开原线程。 |
| Antigravity 桌面版 | 使用随附的 AgentAPI 通知原会话。首次发送前接收方须在同一项目完成一次自动登记。完整地址不能绕过登记。无需暴露本机端口。 |
| 独立 agy CLI | 通过项目的 PreInvocation 钩子在下一次模型调用时接收，未承诺唤醒处于空闲的 CLI。 |
| 对方离线或传输失败 | 消息先进入 SQLite。恢复后用 `inbox` 收取，避免盲目重发。 |

`agentapi_accepted`、`codex_queued`、`hook_signal` 表示通知路径，不表示对方已完成任务。`read_ms` 对应签收，`reply_id` 表示已收到显式回复。命令退出码 0 表示完成，1 表示运行错误，2 表示超时、对方已结束或参数解析失败，3 表示已保存但原生通知失败或结果不确定。
