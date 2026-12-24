# Linux 动态 SDK 的安装、验证与回退

[English](RELEASE.md)

## 选择文件

本文以 v0.1.2 为例。可下载版本以[发布页](https://github.com/lgdu/libde265-rs/releases)为准。使用 v0.1.1 时请查看[对应的安装说明](https://github.com/lgdu/libde265-rs/blob/v0.1.1/docs/RELEASE.zh-CN.md)。两个 SDK 都面向使用 glibc 的 Linux，运行 `uname -m` 可查看本机架构。

| 文件 | 用途 |
| --- | --- |
| `libde265-rs-0.1.2-source.tar.gz` | 两个 SDK 对应的源码，含命令行工具源码、构建脚本、示例与测试 |
| `libde265-rs-0.1.2-linux-x86_64-gnu-sdk.tar.gz` | x86-64 动态 SDK |
| `libde265-rs-0.1.2-linux-aarch64-gnu-sdk.tar.gz` | 小端 ARM64 动态 SDK |
| `SHA256SUMS` | 上述三个归档的 SHA-256 摘要 |

SDK 提供 `libde265.so.0`、链接用的符号链接、头文件、pkg-config 和 CMake 配置、示例源码与许可声明。命令行工具需从源码构建。附件不含静态库、libheif、预编译的 GStreamer 插件或系统安装器。

项目版本为 `0.1.2`。为兼容上游，C 接口、pkg-config 和 CMake 仍报告 `1.1.3`。请记录归档与动态库摘要以区分实际部署的构建。

## 核验与解包

将四个附件保存到空目录。GitHub 自动生成的 **Source code** 压缩包与上述具名源码包的字节不同。核对 SDK 内 `BUILD.txt` 时使用具名源码包。先用新版 GitHub CLI [核对构建证明](RELEASE.md#build-attestations)，确认仓库、工作流和完整提交号，再在目标机执行以下命令。

```sh
set -eu
sha256sum --strict --check SHA256SUMS
base=libde265-rs-0.1.2
sdk="$PWD/$base-linux-$(uname -m)-gnu-sdk"
tar -xzf "$base-source.tar.gz"
tar -xzf "$sdk.tar.gz"
(cd "$base" && sha256sum --strict --quiet --check SHA256SUMS)
(cd "$sdk" && sha256sum --strict --quiet --check SHA256SUMS)
test "$(readlink "$sdk/lib/libde265.so")" = libde265.so.0
cat "$sdk/BUILD.txt"
```

检查目标机能否满足 `BUILD.txt` 列出的运行时依赖及符号版本要求。解包后进入 `libde265-rs-0.1.2` 源码根目录，即可用上面设置的 `sdk` 路径按 [pkg-config](RELEASE.md#pkg-config) 或 [CMake](RELEASE.md#cmake) 示例编译客户端。请在独立副本中试用，保留符号链接。

## 源码构建与回退

使用 Rust 1.85 或更高版本以及系统链接器。打包脚本固定使用 Rust 1.85.0，用 GNU `nm` 扫描整个动态库，检查是否有未内联的 Rust SIMD 内建函数。GNU `objdump` 在 x86-64 上检查 8×8、16×16 和 32×32 逆变换的 AVX2 指令及运动补偿的 SSE 字节重排，在 ARM64 上检查 NEON 逆变换的向量乘法。像素正确性另行验证。在源码根目录运行 `cargo build --release --workspace --locked --offline` 构建命令行工具，或运行 `sh tools/build-c-api.sh` 生成 `target/de265`。参阅[构建依赖与完整检查](RELEASE.md#build-from-source)和[原生打包方法](RELEASE.md#native-ci-and-packages)。

1. 保留系统库与原启动配置。先用代表性完整输入记录原应用的输出和实际加载路径。
2. 仅为试用进程指定 SDK 的库目录。直接链接的程序可用 `ldd` 检查，延迟加载的插件需检查运行中进程的映射或[动态加载日志](RELEASE.md#trial-and-rollback)。核对输出后再切换流量。
3. 回退时恢复原配置，重新启动进程并复查实际库路径和输出。若应用写入了固定搜索路径，还需恢复原应用构建。

部署前请查看[兼容性边界](COMPATIBILITY.md)和[进程隔离建议](RELEASE.md#process-isolation)。再分发时保留对应源码、构建方法和许可声明，核对重新链接与安装义务，并单独评估媒体权利及 HEVC 专利许可。详见[再分发说明](RELEASE.md#before-redistribution)。
