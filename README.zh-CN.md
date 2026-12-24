# libde265-rs

**兼容 libde265 C ABI 的 Rust HEVC 解码器。** 支持通过未经修改的 libheif 解码 HEIC/HIF 照片，也可用动态库或命令行工具解码 HEVC 视频。本项目独立维护，移植自 [libde265 v1.1.3](https://github.com/strukturag/libde265/tree/ba62bf4cfb3242f3bf0a45617ff09e35236e4d82)。

[English](README.md) · [快速开始](#快速开始) · [性能](#性能) · [C 接口](docs/C-API.md) · [命令行和 Rust 示例](docs/USAGE.md) · [贡献指南](CONTRIBUTING.md)

**[下载 v0.1.0](https://github.com/lgdu/libde265-rs/releases/tag/v0.1.0)** · [源码和动态 SDK](docs/RELEASE.zh-CN.md#选择文件)面向采用 glibc 的 Linux x86-64 和小端 ARM64 · [安装与回退](docs/RELEASE.zh-CN.md)

## 性能

在手机、平板和相机拍摄的 **21 张 HEIC/HIF 主图** 上，将 libheif 的解码器从上游版本换为 Rust 版本后，整图解码的几何平均加速比为 **ARM64 1.680×、x86-64 1.288×**。

**历史基准** · Rust `86302fb` 对比上游 libde265 v1.1.3。测量早于 `5d0fc6a` 的修复，未对 v0.1.0 发布包重新测速。

![相对上游，ARM64 和 x86-64 的单线程纯 HEVC 解码加速比分别为 3.150× 和 2.234×，整图解码分别为 1.680× 和 1.288×。](docs/benchmarks/speedup.svg)

- **纯 HEVC 解码（Direct HEVC）**　直接提交预先提取的完整 NAL，0 个工作线程，计入每个图块解码器的创建和销毁。
- **整图解码（Whole image）**　从内存中的完整文件开始，由未经修改的 libheif 1.18.0 解析容器，按默认设置最多并行解码四个 Grid 图块，再以原生位深和色度格式拼图。计时不含磁盘读取和 RGB 导出。

### 峰值内存

在两台机器上，纯解码的 21 张照片逐张峰值驻留内存（RSS）都低于上游。经 libheif 拼成整图后，两台机器各只有 2 张低于上游，进程峰值 RSS 的几何平均略有增加。

![相对上游，ARM64 和 x86-64 的纯解码峰值 RSS 分别降低 23.81% 和 19.91%，整图峰值 RSS 分别增加 1.26% 和 0.62%。](docs/benchmarks/peak-rss.svg)

<details>
<summary><strong>展开 21 张照片的逐图结果、数据表与测试条件</strong></summary>

每对标记对应一张照片。两台机器上，21 张照片的整图解码耗时中位数均低于上游。图中编号与[原始计时数据](docs/benchmarks/rounds.csv)一致。

![整图解码逐图加速比范围，ARM64 为 1.411× 至 2.043×，x86-64 为 1.078× 至 1.878×。](docs/benchmarks/by-photo.svg)

| 测量范围 | 架构 | 加速比 | 峰值 RSS 变化 |
| --- | --- | ---: | ---: |
| 纯 HEVC 解码 | ARM64 | 3.150× | −23.81% |
| 纯 HEVC 解码 | x86-64 | 2.234× | −19.91% |
| 整图解码 | ARM64 | 1.680× | +1.26% |
| 整图解码 | x86-64 | 1.288× | +0.62% |

每张照片交错测量六轮，以上游耗时中位数除以 Rust 耗时中位数，再对 21 张照片的比值取等权几何平均。峰值 RSS 的比值则用 Rust 除以上游。两台 Linux 主机均使用普通 Release、启用 SIMD、无 PGO。ARM64 使用双核 Neoverse N1，x86-64 使用双核四逻辑 CPU 的 Xeon 6982P-C。

</details>

**适用范围与回退。** 相对较早的 Rust 版本 `d02c354`，ARM64 纯解码速度下降 0.62%。同机换库前后可见像素一致。跨机器比较时，21 张中有 13 张整图摘要不同，上游也有相同现象，原因尚未确定。

[基准报告](docs/BENCHMARKS.md) · [全部逐轮数据](docs/benchmarks/rounds.csv) · [独立复测](docs/benchmarks/rechecks.csv) · [离线复算与绘图](docs/BENCHMARKS.md#recompute-offline)

## 快速开始

在源码根目录用 Rust 1.85 或更新版、系统链接器和 GNU coreutils 运行以下命令。Cargo 只需要仓库内的四个包。下例解码随附的完整 Main 10 合成码流，核对内嵌图像哈希和可见像素。

```sh
cargo build --release --workspace --locked --offline
target/release/de265-decode --check-hash crates/de265-core/tests/data/main10.h265 > target/main10.yuv
echo "fe72f82499d563653fb5a4cd1c3ed1fba9f0b9c043f50751c1f4bfbb2eb73226  target/main10.yuv" | sha256sum -c -
```

预期为 6 帧、94×66、`yuv420p10le`，共 111,672 字节。CLI 接收 Annex B 码流。HEIC/HIF 的容器解析、图块拼接和色彩转换由 libheif 等上层程序处理。

Linux 上装有 C 编译器、pkg-config、ldd 和 cmp 时，执行 [`sh tools/check-public.sh`](tools/check-public.sh) 可离线核对 CLI 和 C 客户端输出。默认使用调用线程解码，自动选择适用的 SSE4.1、AVX2、NEON 或标量实现。普通 Release 构建不需要 PGO。

## 使用 C 接口

动态库的 SONAME 为 `libde265.so.0`，导出全部 56 个公开 C 函数。为兼容上游，C 接口、pkg-config 和 CMake 仍报告 `1.1.3`。请用软件包版本和 SHA-256 摘要识别 Rust 构建。

使用 pkg-config 编译随附的 [C 示例](crates/de265-ffi/examples/decode.c)，并对同一份完整输入进行解码。

```sh
sh tools/build-c-api.sh
(
  cd target/de265
  export PKG_CONFIG_PATH=lib/pkgconfig
  cc -std=c11 decode.c $(pkg-config --define-variable=prefix=. --cflags --libs libde265) -o ../decode-c
)
LD_LIBRARY_PATH="$PWD/target/de265/lib" target/decode-c < crates/de265-core/tests/data/main10.h265 > target/main10-c.yuv
cmp target/main10.yuv target/main10-c.yuv
```

最后一行与快速开始中的 CLI 输出逐字节比较。首次试用只给单个进程设置库搜索目录，保留系统库。常驻服务切换和回退时，启动新进程并确认实际装载路径，再迁移请求。另见 [CMake 和 pkg-config](docs/RELEASE.md#cmake)、[试用与回退](docs/RELEASE.md#trial-and-rollback)和[分配器约定](docs/C-API.md#custom-allocators)。

## 使用 Rust 接口

工作区内的 `de265-core` 提供 NAL 解析、参数集和视频解码。依次输入完整 NAL，取出已就绪图像，输入结束后排空。参见[连续解码示例](docs/USAGE.md#streaming-video)。目前没有发布到 crates.io。

## 兼容范围与已知差异

- 使用未经修改的 libheif 1.18.0 和 1.23.7，分别对 21 张主图、13 张缩略图和 5 张 HDR 增益图做同机同版换库核对，可见像素一致。有一张主图的容器与码流标注的色彩范围不同，使用 libheif 1.23.7 时，严格检查警告的客户端在两种解码库下均拒绝了该图。HDR 合成仍未验证。
- Rust `5d0fc6a` 和 `9c280ef` 在原生 ARM64 和云端 x86-64 上各通过 97 组完整码流 C ABI 差分。时间层和动态滤波检查使用 `5d0fc6a`。对 BUMPING_A，Rust 遵循 HM 16.20，抑制部分 v1.1.3 仍会显示的图像。去块和 SAO 开关可影响尚未完成的当前图像。
- **[4K Main 10 长测](docs/COMPATIBILITY.md#endurance)**中，使用 `9c280ef` 的两个 ARM64 进程共同运行约 25 小时 13 分钟，各完成 19 遍并正常退出。两路平均均超过 24 fps，低于源帧率 29.97 fps。两路合计 59 次片内交付间隔超过 200 ms。较早的 x86-64 长测使用 `c371e94`，仅有 14 小时有效记录，缺少最终释放和退出证据。
- **[SIMD 与重置](docs/COMPATIBILITY.md#simd-and-reset)**检查在 ARM64 和 x86-64 上覆盖 7 条完整码流。Rust 和 libde265 v1.1.3 合计解码 196 次（2,828 帧），包括重置后重放。同一输入在相同阶段的帧数、可见像素和 C API 调用轨迹均一致。
- [C ABI](docs/C-API.md#compatibility) 不包括上游私有 C++ 类。自定义分配器的回调时机和工作线程复用可能与上游不同。处理外部文件时应限制并发、积压输入和进程资源。

[兼容性及验证范围](docs/COMPATIBILITY.md) · [进程隔离](docs/RELEASE.md#process-isolation) · [变更记录](CHANGELOG.md) · [安全问题报告](SECURITY.md)

## 许可

本项目独立维护，不代表上游 libde265 或 libheif 项目，也不暗示获得其官方背书。

采用 [LGPL-3.0-or-later](COPYING.LESSER)，附 [GPL v3 全文](COPYING)。上游署名、修改及第三方声明见 [NOTICE](NOTICE) 和[来源与许可](docs/PROVENANCE.md)。分发前请分别核对素材权利和适用的 HEVC 专利许可。
