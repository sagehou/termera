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
