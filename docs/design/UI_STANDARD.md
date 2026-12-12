# Termera UI 规范

本轮重设计覆盖 Windows、macOS、Linux、Android 的 Slint 工作台，以及 Docker 部署的 Svelte 工作台。页面和控件按本规范验收，工作流和能力以 Rust 应用服务提供的状态为准。尺寸基准来自原生设计系统，平台能力以能力矩阵为准。 [工作台交互](../PRODUCT_UX.md) · [原生设计系统](DESIGN_SYSTEM.md) · [Web 部署](../WEB_SERVICE.md) · [平台能力](../PLATFORM_CAPABILITIES.md)

## 工作台布局

| 界面 | 验收条件 |
| --- | --- |
| 桌面及宽屏 Web 导航 | 连接、工作区、文件、活动、设置按同一顺序置于左侧栏，入口随服务能力显示。原生用 176 逻辑 px 展开、52 逻辑 px 收拢及 720 逻辑 px 紧凑断点。以 16 CSS px 为浏览器默认字号，Web 对应 `11rem`、`3.25rem` 与 `45rem`，内容空间不足时优先收拢辅助区。图标态提供可访问名称，当前项用柔和底色配字重或选中图标识别。 [导航选型](https://ui.im0o.top/cases/nav-structure-choice.md) · [侧栏对齐](https://ui.im0o.top/cases/sidebar-header-alignment.md) |
| 连接 | 用可搜索的分组密集行，紧凑宽度优先保留名称、协议和目标。筛选、排序后仍对原连接执行操作。选中行直接提供支持的高频动作，如打开终端或文件。编辑、复制和删除随能力提供明确入口。Web 完成站点验证后进入同一工作台导航，连接清单从导航或「打开连接」进入。 |
| 工作区 | 标签栏承担会话切换和新建入口，终端填满标签栏与底部状态之间的工作区。单窗格直接显示终端，多窗格显示各自目标和焦点边框。空间不足时显示活动窗格和窗格选择器，保留其他窗格的位置与会话身份。溢出标签可横向滚动且当前标签可见。关闭标签页会分离仍运行的会话，在服务仍保留会话时可从活动重新附着。 |
| 文件 | 有足够宽度时用双栏选择来源和去向，紧凑时切换可用窗格。工作区的文件侧栏按需打开，复用现有文件窗格，明确展示当前目标。保持终端最小尺寸，空间不足时提供进入完整文件页的入口。 [分栏和抽屉选型](https://ui.im0o.top/cases/master-detail-drawer-page.md) |
| 活动、设置 | 活动按目标和状态列出会话，可恢复的会话就地提供「重新附着」。设置按任务分组并保留可见字段名，长表单和许可内容可滚动。 |
| Android 手机与窄屏触控 Web | 用独立的连接列表和终端视图。顶部只放返回、当前目标与更多操作。有多个会话时，当前目标打开可滚动的会话选择面板。切到连接列表、会话切换或横竖屏旋转都保留仍运行的会话与活动位置。手机横屏或键盘占据高度时优先显示单窗格，平板空间足够时可用桌面式分窗格，按触控热区验收。 [移动端交互](../PRODUCT_UX.md#client-behavior) |
| 窄桌面窗口 | 收拢侧栏及窗格，继续使用桌面键盘导航。辅助工具打开时维持当前终端的可用空间。 |

## SSH 终端

### 连接与会话

- [ ] **连接目标和信任**　连接行、活动标签与认证弹窗使用可辨认的同一目标。重名时补充服务提供的用户名、主机和端口，或连接标识。连接中就地显示目标与「取消连接」，取消后返回所选连接。原生核对首次 SSH 主机指纹后再认证。密钥变更在认证前阻断，提示目标与核对动作。Web 由部署端预配信任，预配出错时提示对应目标及由管理员核对的项目。 [连接与信任](../PRODUCT_UX.md#connect-and-establish-trust) · [Web 预配](../WEB_SERVICE.md#provision-an-installation)
- [ ] **切换与退出**　输入与粘贴进入当前已捕获的活动窗格。切换会话、焦点离开终端及其键栏、断线时释放捕获。关闭窗格或标签页可从活动找回仍运行的会话。「结束会话」明确目标，影响其他窗格或工作时给出确认。 [会话工作流](../PRODUCT_UX.md#tabs-panes-and-session-ownership)
- [ ] **恢复和断线**　浏览器流断开、页面刷新或移动端回到前台时，按同一身份查询会话状态，仍可附着时恢复原会话。登录过期时先重新验证身份。SSH 传输已断开时给出「重新连接主机」，新连接有独立身份。仅在流可用且会话可写时接受输入，断线丢弃待发送输入，送达结果未知时标明状态。输出缺口就地提示，保留的历史仍可读。 [SSH 断线行为](../SSH.md#forwarding-and-shutdown) · [会话生命周期](../SESSION_RUNTIME.md#lifecycle) · [Web 流契约](../evidence/m0/web/README.md#api-v1)

### 桌面与宽屏 Web

- [ ] **可用终端面积**　从选中连接到开始输入，两端可在同一位置找到「打开终端」、活动会话标签、窗格状态和常用操作。宽屏 Web 参考原生 38 逻辑 px 连接行、32 逻辑 px 标签栏和 22 逻辑 px 状态栏的可见尺寸。以 1280×800、默认终端字号、单窗格和闭合文件侧栏验收，两端至少显示 80 列×24 行。终端以等宽字号按实际可见区域计算网格，窗口、分屏和字体变化后更新有效 PTY 行列，连续缩放期间合并同一尺寸的通知。 [原生布局](DESIGN_SYSTEM.md#layout) · [SSH PTY](../SSH.md) · [终端视口](../TERMINAL.md)
- [ ] **键盘路由**　从 Tab 顺序可到达「捕获输入」和「释放输入」。捕获时，Tab、Esc、方向键及 `Ctrl+C` 按当前终端模式到达活动窗格，已打开的本地弹层先处理自己的键盘事件。释放动作返回窗格工具栏，原生默认用 `Ctrl+Alt+Home` 并支持配置的释放键。Web 为捕获、释放、切换和查找提供可见入口及浏览器可用的键盘释放路径，浏览器与系统保留的快捷键维持自身语义。 [原生终端输入](../TERMINAL.md) · [键盘与焦点](../PRODUCT_UX.md#keyboard-accessibility-and-ui-text)
- [ ] **PTY、选择与粘贴**　用实际 SSH 测试交互 shell、Tab 补全、方向键、清屏与全屏程序进出备用屏，检查光标、ANSI 颜色、中日韩宽字和行列变化。提供查找、选择、复制与粘贴，`Ctrl+C` 的中断与「复制所选文本」各有明确路径。粘贴遵守终端协商的 bracketed paste，无法安全处理的多行粘贴先预览并明确发送目标。Web 剪贴板依赖用户触发与浏览器许可，失败时保留可选文本和平台提供的复制或粘贴路径。 [终端能力](../TERMINAL.md) · [Web 平台行为](../PRODUCT_UX.md#client-behavior)
- [ ] **历史回看**　在输出末尾时跟随新内容。滚到历史、选字或查看搜索结果后保持当前位置，新输出用「回到最新输出」动作承接。终端历史在自身区域滚动，字形、换行和选区跟随终端网格与会话身份。用有界历史、流缺口提示和合并状态播报处理高频输出。 [流式滚动锚点](https://ui.im0o.top/cases/streaming-scroll-anchor.md) · [终端视口](../TERMINAL.md)

### Android 手机与触屏 Web

- [ ] **软键盘和安全区**　点输入入口后才弹出键盘。顶栏维持当前会话与退出入口，终端插入位置和终端键栏保持在软键盘上沿以上。横竖屏、键盘开合及浏览器地址栏变化后按可见区域更新网格，继续用可读字号显示。Android 返回键依次收起软键盘、关闭浮层、返回列表。Web 根据实际可见视口和安全区排布，权限或软键盘行为以目标浏览器实测。 [移动 Web 触控](https://ui.im0o.top/cases/mobile-web-polish.md) · [可见视口](https://ui.im0o.top/cases/stable-mobile-viewport-units.md) · [Android 交互](../PRODUCT_UX.md#client-behavior)
- [ ] **常用终端键**　软键盘打开时显示一行扩展键，按键操作保持当前窗格的输入焦点。在 320 dp 或 320 CSS px 宽度优先保留 `Esc`、`Tab`、`Ctrl`、`↑`、`↓` 和有可访问名称的「更多按键」图标。`Alt`、左右方向键、`Home`、`End`、翻页键及功能键从同一键栏可达。触屏修饰键点按后有状态反馈，发送下一键、切换会话或释放输入时清除。外接键盘可直接使用对应组合键并收起扩展键栏。命令输入关闭自动纠错和首字母大写，IME 选词确认只提交一次文本。 [触控命中](https://ui.im0o.top/cases/touch-target.md) · [输入法](https://ui.im0o.top/cases/ime-composition-guard.md)
- [ ] **触控阅读和选字**　在终端内纵滑回看输出，长按进入选择，复制、粘贴和查找可从会话工具区到达。回看和选字沿用当前键盘状态。切换会话时使用该会话自己的滚动和选区状态，重新捕获后才向当前目标发送按键。 [原生终端输入](../TERMINAL.md)

当前 Web 的已验证路径是服务端 SSH、按行发送及有界文本输出。桌面式布局和 VT 网格、按键注入、PTY 尺寸同步分别验收。Android 原生 SSH 连接器的端到端接入与设备验收仍待完成。 [Web 服务现状](../WEB_SERVICE.md#provision-an-installation) · [Android 原生入口](../../crates/termera-native/src/shell.rs) · [平台验收](../evidence/p23/README.md#open-items)

## 基础验收

- [ ] **文案**　页面和模块由一个标题命名，标题下省略复述句及常驻说明。非必要解释放进默认关闭的 ⓘ 气泡，可用点击、触摸和键盘打开。字段名、关键输入规则、错误、目标和不可逆后果就地显示。按钮写明动作，如「创建连接」「重试复制」「结束会话」。标题、按钮、单句提示和空状态省略句末中文句号，移除营销套话、装饰 Emoji、装饰编号和操作复述。 [去 AI 味](https://ui.im0o.top/tracks/anti-slop.md)
- [ ] **页脚**　有免责声明或界面更新时间的页面将其统一放在页脚，各出现一次。原生版权和许可从设置底部可达，Web 从工作台页脚可达。 [许可和 UI 文案](../PRODUCT_UX.md#keyboard-accessibility-and-ui-text) · [发行要求](../RELEASE.md)
- [ ] **主次**　每个操作组至多一个实心主按钮。次级操作用描边或无底按钮，独立危险操作与常规操作拉开距离。主按钮贴对齐边，右对齐弹窗从左到右由轻到重，左对齐表单从左到右由重到轻，竖排时主按钮在上。灰度截图里能先识别当前工作内容和它的主动作。 [按钮层级](https://ui.im0o.top/cases/button-hierarchy.md) · [灰度检查](https://ui.im0o.top/cases/visual-density-skeleton-test.md) · [按钮排序](https://ui.im0o.top/tracks/anti-slop.md)
- [ ] **间距与表面**　原生沿用 2、4、6、8、12、16、24 逻辑 px 间距。表单标签距字段 4–6，组内字段距 8，组间距 24。表单和内容面板的内边距至少是同组常规间距的 1.25 倍。大区靠底色和留白分开，必要边界用 1 逻辑 px 细线。提示块用柔底、全周细边和语义图标，侧栏与列表的悬停、选中态用底色和文字层级。移除左侧彩色竖条、嵌套卡片及装饰性阴影、渐变和毛玻璃。 [分组间距](https://ui.im0o.top/cases/padding-gap-proximity.md) · [表面选型](https://ui.im0o.top/cases/border-shadow-surface.md) · [去 AI 味](https://ui.im0o.top/tracks/anti-slop.md)
- [ ] **主题与对比度**　用语义色表示画布、表面、文字、强调、焦点和状态。深浅主题分别测量实际前景与背景，普通及次要文字至少 4.5:1，识别控件或状态必需的边界、图标及焦点指示至少 3:1。应用和标准控件同步切换，深色浮层用可辨底色和边界。终端独立保留 ANSI、光标、背景和用户调色板。连接失败、断开和部分完成有短文字及可区分图形。 [对比度](https://ui.im0o.top/cases/contrast-ratio-wcag.md) · [状态信号](https://ui.im0o.top/cases/colorblind-redundant-signal.md) · [主题切换](https://ui.im0o.top/cases/clean-theme-switch.md)
- [ ] **命中范围**　原生桌面精细指针目标至少 32×32 逻辑 px，Web 精细指针至少 32×32 CSS px，Android 至少 48×48 dp，Web 粗指针至少 44×44 CSS px。用原生 26–30 逻辑 px 作为紧凑可见控件基准，按实际命中区域验收。点击边缘也能触发，相邻热区互不重叠。纯图标按钮有可访问名称，静态容器保持默认指针和外观。 [触控热区](https://ui.im0o.top/cases/touch-target.md) · [静态容器](https://ui.im0o.top/cases/static-hover-trap.md)
- [ ] **焦点**　用 Tab、Shift+Tab 走完操作，键盘焦点环至少 2 逻辑 px，在滚动边缘仍完整显示。浮层按 Esc 关闭当前层并回到触发控件。若原控件随当前项移除，焦点依次落到下一项、上一项或空状态按钮。终端捕获输入时可到达「释放输入」并使用配置的释放快捷键。 [焦点环](https://ui.im0o.top/cases/focus-ring-visible.md) · [焦点恢复](https://ui.im0o.top/cases/focus-recovery.md) · [终端键盘行为](../PRODUCT_UX.md#keyboard-accessibility-and-ui-text)
- [ ] **长文本和本地化**　界面文本来自共享 Fluent 目录。用最长译文与 120 字符的无空格输入检查工具栏、列表和表单。名称可尾部省略，文件名保留扩展名，深路径保留直接父级和末段。被省略的信息可用键盘或触控查看和复制，路径、命令、远端输出保持原文。Web 字号调到 200% 时，核心控件可换行或换列并保持可操作。 [截断选型](https://ui.im0o.top/cases/truncation-strategy-choice.md) · [弹性布局](https://ui.im0o.top/cases/line-clamp-flex.md) · [字号放大](https://ui.im0o.top/cases/text-scaling-200.md) · [语言目录](../I18N.md)
- [ ] **输入与恢复**　字段标签常驻，占位符仅举例。首次失焦或提交揭示具体错误，改对即清除，提交后聚焦首个无效字段。用中日文输入法验收 Enter 选词与后续提交，已确认的终端文本只发送一次。超时或断线保留目标和可恢复的表单、文件草稿。结果未知的写入先查状态，再根据服务结果提供重试。保持密码与令牌掩码，相关反馈和测试证据排除秘密及真实终端内容。 [标签](https://ui.im0o.top/cases/label-vs-placeholder.md) · [就地校验](https://ui.im0o.top/cases/inline-validation.md) · [输入法](https://ui.im0o.top/cases/ime-composition-guard.md) · [错误恢复](https://ui.im0o.top/cases/recoverable-error-state.md)
- [ ] **列表和任务边界**　对无界连接清单、文件列表、日志和结果使用虚拟化并遵守服务分页、缓冲限制。滚动末项完整可见，筛选时保持仍存在的选中对象身份。切换页面后可在对应任务区域继续查看进度或取消，结束会话或任务由应用服务执行。 [虚拟滚动边界](https://ui.im0o.top/cases/virtual-scroll-clamp.md) · [后台任务状态](../PRODUCT_UX.md#states-for-asynchronous-work)

## 控件选型

| 控件 | 采用条件与验收 |
| --- | --- |
| 标签页、分段控件、下拉选择 | 工作区会话各有独立内容，用标签页。2–5 项短文字互斥模式用分段控件，如紧凑文件窗格选择。语言、协议等项多或标签较长的值选择用下拉。标签页与分段组的选中状态可读，支持方向键及合理的 Tab 停靠位。 [标签页和分段控件](https://ui.im0o.top/cases/tabs-vs-segmented.md) |
| 开关、复选框 | 拨动立即生效的布尔偏好用开关，保存失败恢复此前状态并就地提示。随表单提交的布尔项和文件多选用复选框，勾选状态可读。 [开关和复选框](https://ui.im0o.top/cases/switch-vs-checkbox.md) |
| Tooltip、Popover、菜单 | Tooltip 用于快捷键等简短只读提示，悬停和聚焦可见。ⓘ 说明及含按钮、链接的内容用显式触发的 Popover。行级命令用单层菜单，高频的 1–2 个动作在行内或选中行工具栏直接提供。 [提示与浮层](https://ui.im0o.top/cases/popover-vs-tooltip.md) · [高频操作](https://ui.im0o.top/cases/primary-action-scent.md) |
| 模态弹窗、侧栏、整页 | 删除、结束共享会话等需要决策的动作使用模态弹窗，列出目标和影响。确认 SSH 信任时就地展示主机、端口、密钥类型和指纹。打开模态时隔离背景，初始焦点落到安全动作，Tab 在内部循环，关闭时还原焦点。短只读预览和属性可用侧栏保留上下文，长编辑流程进入整页。工作区主视图至多叠一个模态层，低频选项在当前层展开。 [弹窗和抽屉](https://ui.im0o.top/cases/modal-vs-drawer.md) · [模态焦点](https://ui.im0o.top/cases/modal-focus-trap-return.md) · [披露层级](https://ui.im0o.top/cases/max-two-level-disclosure.md) · [连接与信任](../PRODUCT_UX.md#connect-and-establish-trust) |
| 单页表单、多步向导 | 创建和编辑连接默认用单页表单，选协议后显示适用字段。需要分步处理依赖关系或独立核对的长流程用向导，标记当前和总步数，返回上一步可继续编辑原草稿。 [表单和向导](https://ui.im0o.top/cases/single-form-vs-stepper.md) |
| 状态徽标、筛选 Chip、标签 | 只读徽标用于计数、协议或需识别的状态。重点强调异常和待处理项。筛选 Chip 可切换且可读出选中态。对象分类用标签，可移除时为移除按钮单独提供名称和热区。 [小型标签选型](https://ui.im0o.top/cases/badge-chip-pill-tag.md) |
| Toast、持久提醒、行内错误 | 保存、复制等用户动作的轻量回执用 Toast，保持焦点并在约 3–5 秒后消退。断线、需要处理的冲突等结果在相应工作区或活动中保留到处理。字段错误就地展示，终端、文件和会话状态按事件合并播报。 [反馈渠道](https://ui.im0o.top/cases/toast-vs-notification.md) |
| 等待指示 | 局部操作超过约 300 ms 后在原按钮位置显示忙态，占位和操作对象保持稳定。首次加载且结构已知时可用等高骨架。超过约 3 秒并能量化的传输用确定进度，未知进度用不定进度和状态文字，可取消时提供就近取消。 [加载提示选型](https://ui.im0o.top/cases/loading-state-selection.md) |
| 空状态 | 每处一句话和一个操作按钮。「没有已保存的连接」配「创建连接」，「没有匹配的连接」配「清除筛选」，「没有打开的窗格」配「打开连接」。加载、错误、未授权分别显示各自状态。 [空状态](https://ui.im0o.top/cases/empty-state-tiers.md) |
| 列表、分页、宽表 | 文件和查询采用服务提供的有界页，保留跨页选项的稳定身份。窄屏连接列表先保留主字段，从行入口查看其他字段。需要同时比较多列数值的结果表首列固定，其他列在表内横向滚动。吸顶表头随所属列表结束退出。 [列表推进方式](https://ui.im0o.top/cases/pagination-loadmore-infinite.md) · [窄屏宽表](https://ui.im0o.top/cases/responsive-table-strategies.md) · [吸顶边界](https://ui.im0o.top/cases/sticky-vs-fixed.md) |

## 细节打磨

- [ ] **控件与数字稳定**　状态切换前按当前语言的最长正常按钮状态预留宽度，悬停、选中与「保存中」切换时相邻项位移为 0。进度百分比、计时和传输速率使用等宽数字或固定宽度的对齐列。文字按钮水平内边距约为垂直的两倍，单侧图标按钮视图形留白收窄图标侧 2–4 逻辑 px，纯图标按钮保持居中。 [状态按钮](https://ui.im0o.top/cases/fixed-width-stateful-button.md) · [无位移悬停](https://ui.im0o.top/cases/hover-layout-shift.md) · [等宽数字](https://ui.im0o.top/cases/tabular-numbers.md) · [光学内边距](https://ui.im0o.top/cases/optical-button-padding.md)
- [ ] **次级行操作**　收藏、复制等重复操作可在行尾预留位置，悬停和键盘进入时显现。触屏常驻直接入口或「更多操作」。主动作和选中反馈持续可见，进入行尾时列表列宽保持稳定。 [行内显现](https://ui.im0o.top/cases/hover-reveal.md)
- [ ] **高级设置**　低频选项默认折叠，折叠内容退出 Tab 顺序。提交命中折叠字段错误时展开该组并聚焦首个错误字段。 [高级选项折叠](https://ui.im0o.top/cases/progressive-disclosure.md)
- [ ] **菜单边缘**　用右键、键盘或可见按钮打开同一组操作。在四角验证菜单翻转或夹紧到可用区域，项目过长时菜单内可滚动。危险命令沉底并用细线隔开。 [上下文菜单](https://ui.im0o.top/cases/context-menu-flip.md)
- [ ] **刷新原位更新**　同一用户、同一资源范围的二次筛选或翻页保留列表高度并显示刷新状态，替换完成前停用依赖新结果的操作。切换账号、租户或权限范围时先清空旧结果。选中末项时验证最后一行完整可见。 [刷新保留旧列表](https://ui.im0o.top/cases/keep-previous-data-refetch.md)
- [ ] **短动效与减弱动效**　让焦点和状态立即响应。需要动画的浮层可随再次触发反向或直接到达新状态。减弱动效时用静态反馈或原位淡入，保留进度和忙态语义。原生缺少可用的系统偏好时，采用静态反馈。 [可打断动效](https://ui.im0o.top/cases/interruptible-motion.md) · [减弱动效](https://ui.im0o.top/cases/reduced-motion-fallback.md)

| 实现位置 | 检查点 |
| --- | --- |
| Slint | 界面色、间距和尺寸来自 `Theme`，标准控件随 `Palette` 同步更新，默认字体使用平台字体。复用 `AppButton`、`NavItem`、`EmptyState`、`ListView` 与 `FileWorkspace`。自定义按钮的 `TouchArea` 覆盖实际命中范围，`FocusScope` 和 `accessible-*` 暴露标签、状态和动作。验证布局、导航和终端输入在原生窗口工作。 [主题令牌](../../crates/termera-native/ui/tokens.slint) · [共享控件](../../crates/termera-native/ui/controls.slint) |
| Svelte | 用 CSS 变量映射原生 `Theme` 的画布、面板、文字、强调色、焦点和危险状态角色，控件复用原生 HTML 语义。按需用 `:focus-visible`、`aria-describedby`、`aria-invalid`、`aria-busy` 表达状态，模态优先用 `<dialog>`。弹性文本列可收缩，局部滚动容器按需用 `scrollbar-gutter: stable`。`color-scheme` 与画布背景同步，支持 `prefers-reduced-motion` 与 `forced-colors`。 [Svelte 工作台](../../proofs/i18n-web/src/WorkspaceApp.svelte) · [滚动条占位](https://ui.im0o.top/cases/scrollbar-gutter-stable.md) · [原生控件主题](https://ui.im0o.top/cases/dark-color-scheme-scrollbar.md) |

## 验收记录

- [ ] **截图**　用同一连接数据和主题并排记录原生桌面与宽屏 Web 的 1280×800 工作区，比较导航、标签、常用动作的位置和终端行列。原生保留 390×844 紧凑截图及 1× 与 2× 捕获。布局改动加验原生 320×420 和 720 逻辑 px 断点两侧，以及 Web 320 CSS px 与 `45rem` 断点两侧。做灰度检查和对比度测量，记录尺寸、主题和提交。 [原生截图工作流](../../.github/workflows/native-ui-visual.yml) · [已有验证记录](VALIDATION.md)
- [ ] **输入和翻译**　按受影响界面验收全键盘、图标按钮名称、弹层关闭回焦和删除回焦。抽查英、简中、繁中、日文及长译文，用中日文输入法确认选词、提交和终端输入捕获。至少一次在对应平台用辅助技术验收状态播报和可访问名称。 [语言规则](../I18N.md) · [P23 验收证据](../evidence/p23/README.md)
- [ ] **SSH 流程**　用可丢弃的测试主机验收连接、信任校验、切换两个会话、捕获和释放、粘贴、备用屏与窗口大小同步。分别模拟浏览器流中断和 SSH 传输断开，核对会话身份、状态反馈和输入队列。保存改动面的 CI 或设备结果。 [原生 Shell 验证](../../.github/workflows/native-shell.yml) · [Web 会话验证](../../.github/workflows/web-service.yml)
- [ ] **手机实测**　在 Android 及支持的触屏浏览器上，以 320 和 390 左右的逻辑宽度检查横竖屏、地址栏或系统安全区、软键盘开合、外接键盘和中日文输入。走完开两个会话、滚动回看、长按复制、多行粘贴和回前台流程。记录键盘打开时插入位置、扩展键、返回控件与活动会话的状态。 [P23 设备验收](../evidence/p23/README.md#open-items)
- [ ] **其他主要流程**　按改动面复验文件窗格切换及传输取消、重试。覆盖空、筛选无结果、加载、错误和有数据状态。用合成数据捕获画面，验证末项可达、焦点与目标身份稳定，关闭视图后由服务维持任务状态。 [原生文件验证](../../.github/workflows/native-shell.yml)
- [ ] **平台证据**　在关联的 GitHub Actions 工作流留受影响平台的回归结果。Android Files 参考现有模拟器流程，触控、软键盘、安全区与旋转另用目标设备记录。每项记下平台、输入方式、场景和证据链接，未覆盖的项标记待验证。 [Android Files 工作流](../../.github/workflows/android-files.yml) · [质量要求](../QUALITY.md#testing)

阅读索引 [UI Notes 目录](https://ui.im0o.top/llms.txt)
