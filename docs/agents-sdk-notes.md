# 从 OpenAI Agents SDK 借鉴的协作方法

HIAI 0.9.1 以 [OpenAI Agents SDK for Python 的这份源码快照](https://github.com/openai/openai-agents-python/tree/86d3b7358c9c1a08aa1b15361ce2f89bd613eb51)为设计参考。上游采用 [MIT 许可](https://github.com/openai/openai-agents-python/blob/86d3b7358c9c1a08aa1b15361ce2f89bd613eb51/LICENSE)。HIAI 保留 Rust、SQLite、本机事件和原会话的运行方式。构建与使用均不需要安装这个 Python 项目。

## 从能力声明到可执行动作

[A2A 客户端的 discover 和 rpc](https://github.com/openai/openai-agents-python/blob/86d3b7358c9c1a08aa1b15361ce2f89bd613eb51/src/agents/extensions/a2a/client.py#L364-L386) 在依赖远程能力卡时会重新获取并核实卡片。[按条件启用协作者的例子](https://github.com/openai/openai-agents-python/blob/86d3b7358c9c1a08aa1b15361ce2f89bd613eb51/examples/agent_patterns/agents_as_tools_conditional.py#L63-L84) 让当前上下文决定哪些协作者可用。

HIAI 把这两件事分开做。技能回答“谁适合”，项目登记、角色绑定、任务权限与可用容量决定“此刻能否交给他”。预览结果可以帮助成员判断，实际写入时必须重新计算。不能把一次预览当作永久分配凭据。没有合格人选时，调用方可以调整要求或明确指定现有角色。

## 并行处理与批次一致性

[独立分支并行示例](https://github.com/openai/openai-agents-python/blob/86d3b7358c9c1a08aa1b15361ce2f89bd613eb51/examples/agent_patterns/parallelization.py#L24-L55) 展示了如何同时发起互不依赖的工作。[A2A 发布逻辑](https://github.com/openai/openai-agents-python/blob/86d3b7358c9c1a08aa1b15361ce2f89bd613eb51/src/agents/extensions/a2a/_publication.py) 在发布前检查整批输入，避免重复标识。

对 HIAI 而言，先确定一个完整可执行的角色分配，再把批内任务和依赖关系放入同一个事务。各独立子项在提交后分别唤醒，等待其他成员或宿主回执时不占用任务写事务。对于征询，显式选定需要回应的人，普通讨论写入记录即可。

## 增量阅读与冲突

[SQLite 会话存储](https://github.com/openai/openai-agents-python/blob/86d3b7358c9c1a08aa1b15361ce2f89bd613eb51/src/agents/memory/sqlite_session.py#L316-L363) 提供了有索引的顺序读取和有界历史窗口。[SQLite 输入队列](https://github.com/openai/openai-agents-python/blob/86d3b7358c9c1a08aa1b15361ce2f89bd613eb51/src/agents/run_input_queue/sqlite.py#L69-L92) 在写入事务内比较预期的版本，再提交成组更新。[移交输入过滤](https://github.com/openai/openai-agents-python/blob/86d3b7358c9c1a08aa1b15361ce2f89bd613eb51/src/agents/extensions/handoff_filters.py#L36-L59) 展示了如何减少下游不需要的上下文。

HIAI 延续本地事件通知。每个参与者有自己的阅读位置，按需读取新发言。需要他人响应时，通知提供受控的定位信息，接收者仍须以当前身份读取对应议题。讨论结论与实际任务动作各自留痕，讨论不能替成员接手或批准任务。

## 适用范围

上游提供了上述模式和基础设施。HIAI 项目内的匹配顺序、容量规则、讨论成员可见范围和归档方式由本项目定义。这里没有启用外部 A2A 服务、远程协作者发现或新增调度模型。
