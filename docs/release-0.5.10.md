## 百度网盘下载

- 修复百度大文件下载时连接数逐渐减少、速度下降的问题。个人网盘和分享下载现在先解析文件的下载地址，再让各分段复用同一个节点。
- 正在下载的百度任务会显示实际连接数。下载入口拒绝访问或限制请求频率时，任务会提示相应原因。

## 实机验证

在同一台电脑上下载同一个 2.83 GiB 百度个人网盘文件，全程平均速度从 4.19 提升到 7.16 MiB/s，耗时从 11 分 31 秒缩短到 6 分 44 秒。

原先下载到 58% 至 64% 时只剩 1 路连接，速度中位数为 1.25 MiB/s。优化后该区间保持 16 路，速度中位数为 7.49 MiB/s。新版全程无中断，文件 MD5 与网盘记录一致。不同网络和节点的速度会有差异。[完整验证记录](https://github.com/sclliang/CloudDownloader/blob/v0.5.10/VERIFICATION.md)

## Windows x64 下载

已在 Windows 上从 v0.5.9 覆盖升级。主窗口与下载引擎启动正常，原有任务记录保留。

- 覆盖升级现有安装可用 [Windows 安装包](https://github.com/sclliang/CloudDownloader/releases/download/v0.5.10/CloudDownloader_0.5.10_x64-setup.exe)。
- 便携版请解压整个目录后运行 `CloudDownloader.exe`。[便携 ZIP](https://github.com/sclliang/CloudDownloader/releases/download/v0.5.10/CloudDownloader-0.5.10-win-x64.zip)
- 校验下载文件可用 [SHA-256 校验清单](https://github.com/sclliang/CloudDownloader/releases/download/v0.5.10/SHA256SUMS-0.5.10.txt)。
