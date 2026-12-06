# DeskSend

<img src="desksend.png" width="104" alt="DeskSend 图标">

**多台 Windows、macOS、Linux 电脑共用一套键鼠，文件与文件夹也能跨系统互传。**

DeskSend 整合 Deskflow 键鼠共享与 LocalSend 局域网文件传输。各端运行同版本 DeskSend 即可使用，无需单独安装或启动 LocalSend。

[下载最新版本](https://github.com/wtyLaziness/desksend-releases/releases/latest) · [源码仓库](https://github.com/wtyLaziness/desksend) · [使用指南](https://github.com/wtyLaziness/desksend/blob/main/docs/使用指南.md) · [更新说明](https://github.com/wtyLaziness/desksend/blob/main/docs/发布与更新.md)

## 主要功能

- **共享键鼠**：按屏幕位置配置主机与副机，使用主机键鼠跨屏操作。
- **键鼠网络优先级**：Windows 会为键鼠连接请求更高优先级，文件传输无固定速率上限。
- **跨屏拖拽与直传**：Windows、macOS 与 Linux X11 支持使用主机共享鼠标双向跨屏拖放（含副机 A 经主机直传副机 B）；三端（含 Linux Wayland）均支持“文件 → 发送文件...”及将文件/文件夹拖入 DeskSend 主窗口直接发送，文件由源电脑直传目标电脑。
- **落点与反馈**：支持桌面和文件管理器落点识别（Windows 资源管理器/桌面、macOS Finder 窗口/桌面、Linux X11 桌面），未命中特定窗口或使用直传时保存到默认“下载”目录并提供剪贴板回退；传输期间显示接收提示、进度与结果，支持取消。
- **内置更新**：Windows 版内置更新器可下载完整包并校验 SHA-256，安装前备份待覆盖程序，保留配置、证书和配对。

## 下载与使用

1. **Windows x64**：下载完整便携包 `DeskSend-<版本>-windows-x64.zip` 完整解压到可写目录后运行 **`DeskSend.exe`**（不要只复制 EXE，也不要在压缩包预览中运行）；或下载安装版 `DeskSend-<版本>-windows-x64.msi`。
2. **macOS arm64**：下载 `DeskSend-<版本>-macos-arm64.tar.gz`，解压获得 `DeskSend.app`。自 v1.1.1 起支持 macOS 15 或更新版本，使用 ad-hoc 签名。跨屏拖拽需要在“辅助功能”中授权。
3. **Linux x64**：下载 `DeskSend-<版本>-linux-x64.tar.gz`，解压后运行 `bin/deskflow`。自 v1.1.1 起以 Ubuntu 24.04 x64 为运行基线，随包提供 Qt 6.8、平台插件、libei 和 libportal，使用系统的 OpenSSL 3 和图形运行库。
4. 主机共享实体键鼠并配置副机屏幕；副机填入主机局域网 IP。首次 TLS 连接时核对证书指纹。
5. 防火墙允许主机入站 **TCP 24800**；使用文件传输时，**所有参与接收的主机和副机均需允许入站 TCP 53318**。

批量发送前，如果有文件被移走、改名或无法读取，整批会停止。重新选择文件后再发送。接收目录已有同名文件时，新文件会加上序号，例如 `照片 (1).jpg`。文件名过长时会缩短以容纳序号，原文件保留。

传输期间切换主机与副机角色，或保存需要重启键鼠共享的设置时，DeskSend 会先询问。选择“否”可保持当前角色并继续传输。

需要从主机操作副机的 UAC 弹窗时，在副机安装 `DeskSend-<版本>-windows-x64.msi`，并开启后台服务和系统身份运行。[UAC 设置步骤](https://github.com/wtyLaziness/desksend/blob/main/docs/使用指南.md#副机的-uac-弹窗无法点击)

如果打开 Geek Uninstaller 等管理员程序后无法跨屏，请在出现问题的电脑上以管理员身份启动 DeskSend。[排查步骤](https://github.com/wtyLaziness/desksend/blob/main/docs/使用指南.md#打开管理员程序后无法跨屏)

自 1.0.9 起，Windows 服务随键鼠共享按需启动。选择托盘菜单中的“退出”会停止后台服务。

副机自己的实体鼠标不能独立触发跨屏切换。嵌套文件夹保留层级，空目录不传输；源文件保留。

## 更新与迁移

使用“帮助 → 检查 DeskSend 更新…”；英文入口为 `Help → Check for DeskSend Updates...`。等待当前文件传输结束后再安装并重启。

便携版与 MSI 安装版均支持在应用内检查、下载并校验 SHA-256 更新包；安装版在点击“安装并重启”后会调用 `msiexec` 升级（也可直接下载新版 MSI 安装）。

手动升级时，先等传输结束并退出旧程序，将新完整包解压到新目录，再将旧目录的**整个 `settings/` 文件夹**复制过去，覆盖新包默认配置。保管好其中的私钥，不要公开上传。

## 源码与许可证

本仓库提供公开版本与更新渠道；开发源码位于 [wtyLaziness/desksend](https://github.com/wtyLaziness/desksend)。自 1.0.8 起，Release 提供 Windows 完整便携 ZIP、MSI 安装包、对应构建源码 `DeskSend-<版本>-source.zip` 和 `SHA256SUMS.txt`；自 1.1.0 起，同步附带 `DeskSend-<版本>-macos-arm64.tar.gz` 与 `DeskSend-<版本>-linux-x64.tar.gz`。Windows 便携包的构建提交及文件哈希记录在 `desksend-build.json` 中。

Deskflow 核心、GUI 及对应修改使用 `GPL-2.0-only WITH LicenseRef-OpenSSL-Exception`；LocalSend 组件及对应修改使用 `Apache-2.0`。保留原作者版权与许可文本，详见[许可证索引](https://github.com/wtyLaziness/desksend/blob/main/LICENSE.md)。
