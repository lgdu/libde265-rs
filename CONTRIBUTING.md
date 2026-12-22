# Contributing

[简体中文](#贡献指南)

On glibc Linux x86-64 or little-endian ARM64, install Rust 1.85+, Cargo, a C compiler, pkg-config, a POSIX shell, GNU coreutils, cmp and ldd. Run `sh tools/check-public.sh` from the repository root. The check uses the bundled complete Main 10 stream and compares the CLI with the C client. It requires no private CI access, external media or network downloads once the toolchain is installed.

For the extended checks, install C++11, CMake 3.15 or newer, a build tool and GNU binutils. Run `sh tools/check-public.sh --full`. It verifies the exported symbols, SONAME, downstream clients and a complete 75-frame WPP stream with worker reuse. Use the [verification instructions](docs/PROVENANCE.md) for the bundled media.

Keep each change focused. Describe its purpose, the revision, host architecture, toolchain and checks performed. Record any regressions or untested paths. For decoder comparisons, use complete, valid originals, report frame counts and visible-plane hashes, and explain differences from upstream. Use a standard Release build without PGO for performance results. Keep the public libde265 v1.1.3 ABI intact.

Retain attribution and license notices. Document the source and redistribution terms of new fixtures. Keep private photos and identifying metadata out of reports. See [security reporting](SECURITY.md) for sensitive issues.

## 贡献指南

欢迎报告解码差异、改进文档和测试，或提交代码。涉及安全问题时，请按 [安全报告说明](SECURITY.md) 处理，避免在公开 Issue 或 PR 中披露细节。

## 在本机开始

在 Linux x86-64 或小端 ARM64 上准备 Rust 1.85 或更新版本、Cargo、C 编译器 `cc`、`pkg-config`、POSIX shell、GNU coreutils、`cmp` 和 `ldd`。从仓库根目录运行以下命令。

```sh
sh tools/check-public.sh
```

[本地检查脚本](tools/check-public.sh)使用普通 Release 构建，不启用 PGO。它校验仓库自带的完整 [Main 10 码流](crates/de265-core/tests/data/main10.h265)，用 Rust 命令行检查逐图 SEI 哈希，再编译 C SDK 示例，确认加载本次构建的 `libde265.so.0`。两条路径的 6 帧 94×66 可见像素应逐字节一致并匹配固定 SHA-256。

工具链安装后可离线执行。无需自托管 Runner、私有仓库历史、旧构建产物或实拍照片。修改 Rust 代码后，可安装 rustfmt 和 Clippy，用以下命令检查格式和编译警告。

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --offline --locked -- -D warnings
```

在上述环境中另装 C++11 编译器、CMake 3.15 或更新版本、构建工具和 GNU binutils，运行 `sh tools/check-public.sh --full`，可核对 56 个 C 接口、2 个辅助符号、SONAME、下游客户端，以及完整 75 帧 WPP 流的输出和资源回收。

## 选择贡献入口

先查阅[变更记录](CHANGELOG.md)与[兼容性](docs/COMPATIBILITY.md)，确认已有实现和已知差异。尽量让一个 PR 聚焦一个问题。

| 想改进的内容 | 从哪里开始 |
|---|---|
| 码流解析、像素重建、参考帧和输出顺序 | [de265-core](crates/de265-core/src/) 和 [图像交付说明](docs/COMPATIBILITY.md#output-and-control-timing) |
| C 接口、图像分配和释放 | [de265-ffi](crates/de265-ffi/) 和 [C API 说明](docs/C-API.md)。保持 libde265 v1.1.3 公开 ABI 兼容 |
| CPU 加速 | [de265-simd](crates/de265-simd/src/)。保留标量回退，说明 `unsafe` 代码的指令集和内存访问前提 |
| 命令行、验证脚本和文档 | [de265-cli](crates/de265-cli/src/)、[对照工具](tools/reference/) 和 [验收说明](docs/PROVENANCE.md) |

## 在 PR 中提供可复核的证据

- 说明问题、预期行为、改动原因和复现命令。列出提交版本、系统架构、工具链版本和实际运行的检查。保留失败项、已知差异、性能回退和未测范围。
- 解码问题请记录输入来源与 SHA-256、位深、色度格式、线程数和显示帧数。能定位时注明首个不同的帧及分量。与原版结果冲突时，附规范条款、官方参考摘要或独立解码器的结果。
- 性能改动优先核对单线程。在同一台机器上用普通 Release、默认 SIMD、无 PGO 交替测量改动前后版本，记录每轮耗时和峰值 RSS。将热点采样与正式计时分开。

## 测试素材与许可

只用完整合法的原始码流或照片进行解码测试。扩展检查前先核对脚本及其间接调用，避开截断、损坏、变异和其他异常输入用例。

公开报告优先提供可复现的生成命令、摘要和已脱敏的日志。请勿上传私人照片、含位置或设备标识的元数据，也不要分享未经授权的素材及其解码输出。新增样本需说明来源、生成方式、再分发许可和校验摘要。

项目采用 [LGPL-3.0-or-later](COPYING.LESSER)。请保留已有署名与许可声明，引入第三方内容时注明来源和修改范围，并核对 [NOTICE](NOTICE) 和[来源与分发说明](docs/PROVENANCE.md)。
