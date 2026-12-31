# 开发与测试

HIAI 使用 Rust 2024，最低 Rust 版本以 `Cargo.toml` 为准。工作台和壁纸静态资源直接嵌入程序，无需前端构建。修改资源后请重新编译。

## 本机开发

```powershell
cargo fmt --check
cargo test --locked
cargo build --release --locked
node --test tests/board-fps.test.cjs tests/relations.test.cjs tests/role-motion.test.cjs
```

`tests/isolated.rs` 在临时目录编译两个离线 CLI 测试替身，使用真实 Git 工作区。只在测试子进程设置临时 PATH 和 HIAI_HOME，不接入本机账户。Windows 文件测试需要临时目录允许创建硬链接。已安装 Codex 桌面版的机器可以选跑单独的程序定位检查。

```powershell
cargo test --locked installed_desktop_cli_is_available_to_the_workbench -- --ignored
```

可选浏览器回归使用 `playwright-core` 与本机 Chromium。设置 `HIAI_BROWSER` 指向浏览器程序，`HIAI_TEST_BINARY` 指向编译产物，执行 `node tests/studio.cjs`。测试使用临时空库，在没有 Git 仓库的目录验证失败展示，不会调用模型。

## 变更范围

- 桌面投递和短任务各自只有一条执行路径。禁止在失败后切换到另一种传输方式或自动重发。
- 工作台和 CLI 调用相同的 Rust 函数。匿名看板无管理入口。
- 报告、补丁和用量是主要验收依据。变更报告格式时同时更新 `src/report.json`、解析器、测试样例和工作台。
- 不提交真实账户信息、运行数据库、访问链接、个人项目地址、模型日志或聊天截图。仓库使用 [MITNC-1.0](LICENSE)。
