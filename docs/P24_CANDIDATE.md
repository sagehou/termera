# Termera 三端同版本验收

这是 [#94](https://github.com/sagehou/termera/issues/94) 的可运行验收候选，不是生产发布。
以 [终稿](https://github.com/sagehou/termera/blob/03bbdcf0354644a33c11836003efe73ea4d882df/docs/design/p24-approved/README.md) 为准，不以早期原型作为验收依据。

## 下载与启动

在当前候选 PR 的 **Checks → Test build** 打开同一个运行记录，找到以下三个产物。
确认最终汇总通过，并且三个包的文件名和包内说明都指向同一提交。解开 Actions 外层下载包后，先核对内层归档的
`.sha256`（Windows 用 `Get-FileHash`，Linux 用 `sha256sum -c`）。不要混用旧草稿的包。

| 产物 | 启动 | 边界 |
|---|---|---|
| `test-build-windows-x64` | 解开内层 ZIP，保留同目录中的 Ghostty DLL 和许可证，运行 `termera.exe`。 | 未签名便携测试程序，不是安装器。不要修改 Windows 安全策略。 |
| `test-build-android-arm64` | 在测试设备或空白测试环境打开内层 APK。 | ARM64 调试签名版；如提示签名冲突，不要卸载有数据的旧版。默认包包含 SSH 密码登录、Ghostty VT 和 SFTP 单文件传输（每个文件不超过 4 MiB），尚待 ARM64 真机验收。 |
| `test-build-web-container` | 解开内层归档，执行 `docker load -i termera-web-service.tar`，使用命令输出的镜像标签。 | 只在隔离的测试实例启动。按 [Web 部署说明](WEB_SERVICE.md#provision-an-installation) 建测试账户、持久化目录和 SSH 目标；不要复用生产凭据或卷。 |

## 验收顺序

1. **Windows：** 从左下角打开设置，改语言或对比度，返回原工作区并重启确认设置保留。开本地 PowerShell；用已授权的测试 SSH 主机和 SFTP 确认终端及文件可以独立操作。用 Ctrl+Shift+F 搜索，按 Esc 回终端；普通 Ctrl+F 仍发给远端。分别用 100% 和 150% DPI。
2. **Android：** 在配置表单中检查竖屏原生中文输入、键盘收起和前后台恢复。用系统目录选择器打开测试目录、刷新、撤回权限并重新选择。新建 SSH 主机，独立核对指纹后连接。检查中文组合输入、旋转、会话切换、辅助按键、断网后手动重连以及主机密钥变更时拒绝登录。记录设备型号、系统和输入法，模拟器回显单独记录。
3. **Docker Web：** 用测试账户在 HTTPS/WSS 下开两条 SSH 连接。在 A 启动上传，切 B 使用终端，再回 A，确认目录与传输保留并检查下载的 SHA-256；另用同样流程确认主动取消不发布文件。测试 UTF-8 文本只读预览和关闭/切换右侧面板后终端仍可操作。
4. **Web AI：** 并行开启两个聊天，核对目标绑定到具体 SSH 连接而不是主机名；确认输入草稿不串。自动化使用脚本模型，未配置的部署不能用它获取真实模型答复。不会抓取终端内容或执行命令。

记录提交、设备或浏览器、分辨率/DPI、输入法、复现步骤和结果。不上传密钥、口令、会话令牌或真实终端内容。
生产签名、升级和回滚单独走 [发布流程](RELEASE.md)，不能由这些验证替代。
