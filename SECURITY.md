# Reporting a security concern

This independent Rust port has no guaranteed long-term support window. Include the package version and archive SHA-256 or the full Git revision in your report. The C API returns the upstream compatibility version, which cannot identify a particular Rust build.

Use **Security → Report a vulnerability** on this repository if that private option is available. Otherwise, use an existing private contact with the project maintainer. If you have no private channel, request one without posting any technical details. This repository has no designated public security email address at present.

Keep sensitive details out of public issues, pull requests and CI logs. In private, include the affected component, platform, build settings, observed impact and any steps needed to identify the affected version. Remove personal data, location metadata and confidential media. Send only material you have permission to share.

For ordinary decoding or integration differences, see [CONTRIBUTING.md](CONTRIBUTING.md). For service deployments, see [resource limits](docs/C-API.md#security-limits) and [process isolation](docs/RELEASE.md#process-isolation).

## 安全问题报告

本项目为独立维护的 Rust 移植，未承诺长期支持周期。请提供软件包版本和归档 SHA-256，或完整 Git 提交号。C 接口返回的是上游兼容版本，无法据此识别 Rust 构建。

如果本仓库的 **Security** 页面提供 **Report a vulnerability**，请使用该私密入口。否则可通过与维护者已有的私密联系方式报告。若尚无私密渠道，请先仅请求建立联系，不要公开技术细节。当前未指定对外的安全报告邮箱。

请勿在公开 Issue、PR 或 CI 日志中披露敏感信息。私下说明受影响的组件、平台、构建选项和影响范围，去除个人信息、位置元数据和保密媒体。只提供有权分享的材料。普通解码和集成问题请参阅[贡献指南](CONTRIBUTING.md)。
