## 百度网盘下载

- 新增百度网盘独立分段下载器：个人网盘和分享下载支持 16、32、64 路连接（默认 32），不再受 aria2 单服务器 16 路上限；任务显示实际连接数。
- 遇到 HTTP 429 限流时自动将连接数减半重试（最低 16 路）；支持 `.cdstate` 断点续传、暂停、继续和移除清理。
- 保留 v0.5.10 的单节点复用逻辑，下载地址解析和分段校验保持一致。

## 百度网盘上传

- 上传分片按文件大小自动使用 4、16、64 MiB，采用流式 multipart 上传，降低大分片和高并发的内存占用。
- 大文件上传前并行计算分片 MD5；恢复任务时，本地文件未变化则复用已保存的分片校验值。
- 通过 `locateupload` 获取并轮换百度 PCS 上传节点，失败时回退默认节点；每文件可选 1、2、4、8、16、32 路并发（默认 8 路），最多 4 个文件同时上传，总并发上限 32。
- 上传进度和速度按流式传输实时刷新；暂停或失败时按百度已确认分片重新计算进度。

## 普通下载

- 遇到 Cloudflare 浏览器验证挑战时给出明确提示，不再误报为普通连接失败。

## 实机验证

在同一台 Windows 电脑和同一网络下实测：

- 百度 32 路原生下载约 6.0–6.3 MiB/s；同期清华、华为、北外高速镜像（8–16 路）约 5.9–7.0 MiB/s。
- 百度多 CDN 节点、HTTP/HTTPS 下载，以及上传 8/16/32 并发、不同分片和上传节点模式均稳定在约 6–7 MiB/s。
- 官方客户端在同网络下也约 6–7 MB/s，确认当前网络出口约 50–60 Mbps，程序已跑满带宽。换到更高带宽的网络后，可选用 64 路下载和 16/32 路上传并发。

Rust 自动化测试 86 项通过，1 项需要另提供在线分享的测试跳过；Rust 格式、Clippy 全目标检查、前端类型检查和生产构建均通过。[完整验证记录](https://github.com/sclliang/CloudDownloader/blob/v0.5.11/VERIFICATION.md)

## Windows x64 下载

- 覆盖升级现有安装可用 [Windows 安装包](https://github.com/sclliang/CloudDownloader/releases/download/v0.5.11/CloudDownloader_0.5.11_x64-setup.exe)。
- 便携版请解压整个目录后运行 `CloudDownloader.exe`。[便携 ZIP](https://github.com/sclliang/CloudDownloader/releases/download/v0.5.11/CloudDownloader-0.5.11-win-x64.zip)
- 校验下载文件可用 [SHA-256 校验清单](https://github.com/sclliang/CloudDownloader/releases/download/v0.5.11/SHA256SUMS-0.5.11.txt)。
