# Changelog

## 0.7.7 · 首个公开源码版本

- 同一工作台管理多个本机项目，支持托管、桌面新建和绑定已有会话三种角色方式。
- 用 `team.toml` 定义职责，按角色名或会话地址收发消息。SQLite 保留消息、签收和回复状态。
- 用户级钩子按项目启用，通知通过本机事件、原生队列或 AgentAPI 送达。混合宿主环境会核实原会话。
- 团队图和只读看板共享受力模型。通信增加拉力，每小时保留 90%。近距离接触尺度为上一版的 1.5 倍。
- 独立只读看板支持固定本机链接与目标帧率。匿名视图不显示角色名和消息正文。

This is the first public source snapshot. The interface is in Chinese. See the [English guide](README.en.md) for build instructions, team setup and the license.
