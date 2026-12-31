## 首页预览和复制直链

- 粘贴 HTTP(S) 文件链接或支持的网盘分享，点击「解析链接」即可查看可用的文件直链，无需先创建下载任务。
- 在当前目录逐条获取地址，支持复制单条、复制选中项或复制全部已获取的直链。可停止获取、单独重试或刷新过期地址。
- 磁力链接或种子提供 HTTP(S) 下载源时，显示对应文件地址。没有这类地址时仍可使用 BT 下载。

## 百度网盘与 IDM

- 在「我的网盘」或分享列表选中一个文件，可查看、复制直链或发送到已安装的 Internet Download Manager。
- 部分外部分享可能无法直接取链。程序会尝试核对当前账号已保存的副本。点击「转存并取链」并确认后，才会将仍需转存的文件保存到网盘根目录。副本占用网盘空间，不会自动删除。
- 单文件下载先获取地址，避免取链失败留下新的零进度任务。再次下载时可复用尚未写入文件、没有断点的对应失败记录。

网盘直链可能过期，也可能需要登录状态或特定请求头。请勿公开临时地址。外部分享的转存流程已通过模拟测试，尚未用真实账号验证。详见[验证记录](https://github.com/sclliang/CloudDownloader/blob/v0.5.14/VERIFICATION.md)。

## Windows x64 下载

- [安装版 EXE](https://github.com/sclliang/CloudDownloader/releases/download/v0.5.14/CloudDownloader_0.5.14_x64-setup.exe) 适合日常安装或升级。
- [便携版 ZIP](https://github.com/sclliang/CloudDownloader/releases/download/v0.5.14/CloudDownloader-0.5.14-win-x64.zip) 请完整解压后运行 `CloudDownloader.exe`。
- [SHA-256 校验清单](https://github.com/sclliang/CloudDownloader/releases/download/v0.5.14/SHA256SUMS-0.5.14.txt)
