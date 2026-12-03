# SPDX-License-Identifier: GPL-3.0-only

settings-title = 设置
language-label = 界面语言
language-system-default = 跟随系统
language-english = English
language-simplified-chinese = 简体中文

connection-open = 连接到 { $profile }
connection-count = { $number } 个连接
recent-activity = 最近活动 { $date }
locale-save-error = 无法保存语言偏好。

shell-commands = 命令
shell-search-commands = 搜索命令
shell-no-commands = 没有匹配的命令。
shell-connections = 连接
shell-workspace = 工作区
shell-activity = 活动
shell-no-connections = 没有已保存的连接。
shell-no-panes = 没有打开的窗格。
shell-no-activity = 没有活动会话。
shell-create-connection = 创建连接
shell-open-connection = 打开连接
shell-open-terminal = 打开终端
shell-open-files = 打开文件
shell-open-desktop = 打开远程桌面
shell-split-right = 向右拆分
shell-split-below = 向下拆分
shell-close-pane = 关闭窗格
shell-close-tab = 关闭标签页
shell-reattach = 重新附加
shell-end-session = 结束会话
shell-cancel = 取消
shell-save = 保存
shell-name = 连接名称
shell-host = 主机（本地 Shell 可留空）
shell-legal = 关于和法律信息
shell-license-text = GNU 通用公共许可证第 3 版
shell-copyright = 版权所有 © 2026 Termera 贡献者。
shell-warranty = Termera 不提供担保。您可以依据 GPL 第 3 版重新分发和修改本软件。
shell-local-shell = 本地 Shell
shell-detached = 已分离
shell-active = 活动中
shell-preview-session = 预览会话
shell-working = 正在处理…
shell-failed = 操作未完成。
shell-invalid-connection = 请输入连接名称和不带协议的主机名或 IP 地址。
shell-permission-denied = 权限不足。
shell-resource-limit = 已达到工作区的会话或窗格上限。
shell-end-confirmation = 结束 { $profile } 的会话？
shell-open-command = 打开 { $profile }
shell-terminal-capture = 捕获输入
shell-terminal-release = 释放输入
shell-terminal-input = 终端输入
shell-terminal-select = 选取文本
shell-terminal-find = 查找终端文本
shell-terminal-match-position = 第 { $index } 处，共 { $count } 处
shell-terminal-no-matches = 没有匹配结果
shell-terminal-broadcast = 广播输入
shell-terminal-open-link = 打开链接
shell-terminal-link-open-error = 无法打开链接。

workspace-page-title = 终端工作区 · Termera
workspace-skip-main = 跳到工作区
workspace-heading = Termera
workspace-notes-toggle = 工作区说明
workspace-note-token = 请输入 64 位十六进制访问令牌。令牌仅保存在内存中，绝不写入本地存储、URL 或日志。
workspace-note-session = 断线会话在服务端保留 10 秒供手动重连，浏览器不会自动重发输入。单个会话最多保留 64 Ki 字符输出。

access-heading = 访问验证
access-token-label = 访问令牌
access-submit = 验证令牌
access-authenticated = 已验证
access-clear = 清除令牌
access-token-invalid = 请输入 64 位十六进制访问令牌。

connections-heading = 连接
connections-refresh = 刷新连接
connections-empty-unauthenticated = 验证访问令牌后加载可用连接。
connections-focus-token = 填写访问令牌
connections-empty = 暂无可用连接。
protocol-local-shell = 本地终端
protocol-ssh = SSH
protocol-vnc = VNC
capability-terminal-unavailable = 不支持终端

terminal-heading = 终端
sessions-list-label = 已打开会话
terminal-empty = 当前没有活动的终端会话。
terminal-open-action = 打开终端
session-reconnect = 重新连接
session-end = 结束会话

session-state-created = 已创建
session-state-connecting = 连接中
session-state-active = 活动中
session-state-reconnecting = 重连中
session-state-closing = 关闭中
session-state-closed = 已关闭
session-state-failed = 已失败

stream-state-connecting = 流连接中
stream-state-connected = 流已连接
stream-state-disconnected = 流已断开
stream-state-closed = 流已关闭

terminal-output-label = { $profile } 的终端输出
terminal-missed-output = 流曾中断，断线期间的部分输出可能已丢失。
terminal-gap-skipped = 输出流已跳过 { $skipped } 个分片。
terminal-output-truncated = 仅保留最近 { $limit } 个字符。

terminal-input-label = 终端输入
terminal-send = 发送
terminal-input-too-long = 输入超过 4,096 字节 UTF-8 单帧上限。
terminal-input-busy = 发送队列繁忙，未重发输入。
terminal-input-disconnected = 请先重新连接终端流后再发送输入。

status-authenticated = 访问令牌已验证。
status-token-cleared = 已从内存清除访问令牌。
status-session-opened = 已为 { $profile } 打开终端会话。
status-session-disconnected = { $profile } 的终端流已断开，可在 10 秒内手动重新连接。
status-session-reconnected = 已重新连接 { $profile } 的终端流。
status-session-ended = 已结束 { $profile } 的终端会话。

error-unauthorized = 访问令牌无效或已过期。
error-not-found = 未找到目标连接或会话；断线超过 10 秒会话将自动过期。
error-resource-exhausted = 资源已达上限，请稍后再试。
error-conflict = 该会话流已在其他客户端连接。
error-invalid-input = 请求参数无效。
error-unsupported = 所请求的能力不受支持。
error-deadline-exceeded = 请求超时。
error-unavailable = 服务或会话传输暂不可用。
error-network = 网络请求失败。
error-unexpected = 操作失败（{ $code }）。

workspace-footer = 版权所有 © 2026 Termera contributors · 不提供任何担保，可按 GNU GPLv3（GPL-3.0-only）条款再分发 · { $date }
workspace-license-link = GNU GPLv3 许可全文

files-title = 文件
files-unmounted = 尚未打开本地文件夹。
files-open-folder = 打开文件夹
files-change-folder = 更换文件夹
files-folder-path = 文件夹的绝对路径
files-directory = 文件夹
files-link = 符号链接
files-other = 特殊文件
files-size = { $bytes } 字节
files-invalid-path = 请输入文件夹的绝对路径。
files-not-found = 文件或文件夹不可用。
files-destination-exists = 目标位置已有同名文件。
files-copy-cancelled = 已取消复制。
files-copy-complete = 文件已复制。
files-timed-out = 文件操作超时。
files-left = 左栏
files-right = 右栏
files-entries = 文件夹内容
files-file = 文件
files-empty = 此文件夹为空。
files-go-up = 上级文件夹
files-refresh = 刷新
files-load-more = 加载更多
files-copy-to-other = 复制到另一栏
files-cancel-copy = 取消复制
files-loading = 正在加载文件…
files-copy-in-progress = 正在复制文件…
