### Hammerwright 的简体中文文本。
### MACHINE-DRAFTED FIRST PASS: drafted by a machine and not yet reviewed
### by a fluent speaker. Review it before relying on it (DECISIONS.md,
### "Internationalisation"; docs: "Languages").
### Covers the visitors' pages, account pages, mail, errors and the
### admin's main screens. Lookup falls back zh-Hans → zh → English;
### anything missing is listed by `engine doctor`. Chinese has no plural
### forms: every select expression here has only its default variant
### (and an exact [0] where a zero reads differently).

-brand = Hammerwright

## Site pages

all = 全部
breadcrumb = 面包屑导航
browse = 浏览
built-with = 构建工具：
chart = 图表
clear = 清除
close = 关闭
data = 数据
filter = 筛选
filter-by = 按{ $vocabulary }筛选
form-back = 上一步
form-choose = 请选择…
form-required = （必填）
form-step-done = （已完成）
form-steps = 步骤
gallery = 图库
get-started = 开始
home-latest = 最新内容
label = 标签
leave-empty = 请勿填写此项
menu = 菜单
nav-main = 主导航
next = 下一页
not-found-home = 返回首页
not-found-text = 此地址没有页面。它可能已被移动，或者链接有误。
not-found-title = 找不到页面
nothing-to-show = 没有可显示的内容。
nothing-yet = 这里还没有内容。
on-this-page = 本页内容
open = 打开
open-as-page = （以页面打开）
page-of = 第 { $page } 页，共 { $pages } 页
pagination = 分页
pagination-newer = ← 较新
pagination-older = 较旧 →
previous = 上一页
previous-and-next = 上一篇和下一篇
related = 相关内容
search = 搜索
search-more = 更多结果
search-needs-js = 本站搜索需要 JavaScript。
search-pages = 结果页
search-previous = 上一页结果
search-results =
    { $count ->
        [0] 没有找到“{ $query }”的结果
       *[other] 找到 { $count } 条“{ $query }”的结果
    }
search-try-other = 请尝试其他或更少的关键词。
skip-to-content = 跳到正文
table-none = 无
table-range = 第 { $first }–{ $last } 条，共 { $total } 条
value = 值

## Account pages

account-admin = 管理后台
account-deleted-person = 已删除的账户
account-profile = 个人资料
ask-new-link = 重新获取链接
back-to-sign-in = 返回登录
change-password = 修改密码
change-your-password = 修改您的密码
check-email = 请查收邮件
confirm-link-invalid = 此确认链接无效：已被使用或已过期。请登录以获取新链接。
continue = 继续
create-account = 创建账户
create-account-button = 创建账户
current-password = 当前密码
email-address = 电子邮件地址
forgot-password = 忘记密码？
form-expired = 表单已过期
form-expired-text = 此表单未被接受：缺少安全令牌、令牌已过期，或表单来自其他网站。请返回、刷新页面后重试。
form-not-accepted = 此表单未被接受。
have-account = 已有账户？
link-not-valid = 链接无效
login-invalid = 电子邮件地址或密码不正确。
login-limited = 失败次数过多。请等待 15 分钟后重试，或重置密码。
mail-reset-button = 设置新密码
name = 姓名
new-password = 新密码
new-password-again = 再次输入新密码
notice-logout = 您已退出登录。
notice-name = 姓名已保存。
notice-oidc-already = 该登录方式已与您的账户关联。
notice-oidc-last = 未解除关联：您的账户没有密码，这是您唯一的登录方式。请先设置密码（在登录页使用“忘记密码？”）。
notice-oidc-linked = 登录服务已与您的账户关联。
notice-oidc-unlinked = 登录服务已解除关联。
notice-password = 密码已修改。其他设备已退出登录。
notice-preferences = 语言和时区已保存。
notice-reset = 密码已修改。请使用新密码登录。
notice-totp-off = 两步登录已关闭。
notice-totp-on = 两步登录已开启。
notice-verified = 电子邮件地址已确认。请登录以继续。
or-sign-in-with = 或使用以下方式登录
password = 密码
password-help-words = 至少 12 个字符。几个互不相关的词就是不错的密码。
password-length-help = 至少 12 个字符。
profile-language = 语言
profile-language-heading = 语言和时区
profile-language-help = 这些页面和网站发给您的邮件所用的语言，以及显示时间所用的时区。
profile-save-language = 保存语言和时区
profile-site-default = 网站默认
profile-this = 此项
profile-time-zone = 时区
profile-time-zone-help = 时区名称，例如 Asia/Shanghai 或 Europe/London；留空则使用网站的时区。
profile-time-zone-unknown = 没有这个名称的时区。
register-limited = 您所在网络最近创建的账户过多。请稍后再试。
reset-link-invalid = 此重置密码链接无效、已被使用或已过期。
reset-sent = 如果存在使用该地址的账户，设置新密码的链接已发出。链接可使用一次，有效期一小时。
reset-your-password = 重置密码
save-name = 保存姓名
send-reset-link = 发送重置链接
set-password = 设置密码
sign-in = 登录
sign-in-with = 使用 { $provider } 登录
sign-out = 退出登录
sso-heading = 登录服务
sso-last = 您的账户没有密码：请至少保留一个已关联的登录服务，或在登录页通过“忘记密码？”设置密码。
sso-link = 关联 { $provider }
sso-linked = 已关联
sso-no-longer-offered = 本网站已不再提供
sso-not-linked = 未关联。
sso-text = 使用您的其他账户登录，无需本站密码。
sso-unlink = 解除关联 { $provider }
this-password = 此密码
totp-code = 应用中的验证码
totp-code-app = 身份验证器应用中的验证码
totp-heading = 两步登录
totp-key = 密钥：
totp-limited = 失败次数过多。请等待 15 分钟后重新登录。
totp-off-text = 已关闭。要开启，请用身份验证器应用扫描此二维码（或手动添加基于时间的密钥），然后输入应用显示的验证码。
totp-on-text = 已开启。登录时需要身份验证器应用中的验证码。
totp-password-to-off = 输入密码以关闭
totp-qr-caption = 包含两步登录密钥的二维码
totp-the-code = 验证码
totp-turn-off = 关闭两步登录
totp-turn-on = 开启两步登录
totp-unavailable = 已关闭。本网站尚未提供两步登录。
totp-wrong = 验证码不正确。请使用应用中当前的验证码。
your-name = 您的姓名
your-profile = 您的个人资料

## Errors

no-such-page = 没有这个页面。
not-found = 未找到
server-error-text = 服务器未能完成此请求。请稍后再试。
something-wrong = 出错了
unavailable-retry =
    { $unit ->
        [moment] 请稍后再试。
        [seconds] 请在大约 { $n } 秒后重试。
       *[minutes] 请在大约 { $n } 分钟后重试。
    }
unavailable-text = { $what }暂时不可用。网站的其他部分正常运行。
unavailable-title = 暂时不可用
unavailable-what =
    { $compartment ->
        [health] 健康检查
        [sign-in] 登录
        [forms] 提交此表单
        [payments] 商店
        [search] 搜索
        [realtime] 实时更新
        [api] API
        [editing] 编辑
        [jobs] 后台任务
        [mail] 发送邮件
        [webhooks] Webhook
        [sharing] 订阅源和分享卡片
       *[other] 此页面
    }

## Mail

mail-copy-link = 或者将此地址复制到浏览器中：{ $link }
mail-decision-approved-text = { $who } 已批准并发布{ $kind } { $title }。
mail-decision-back-text = { $who } 已将{ $kind } { $title } 退回修改。
mail-decision-changes = 需要修改
mail-decision-note = 备注：{ $note }
mail-decision-published = 已发布
mail-hello = 您好：
mail-hello-name = { $name }，您好：
mail-ignore = 如果这不是您的请求，请忽略此邮件。
mail-link-once = 该链接可使用一次，{ $minutes } 分钟后过期。
mail-link-once-hours = 该链接可使用一次，{ $hours } 小时后过期
mail-notify-subject = 新的{ $form } #{ $id }
mail-notify-text = { $site } 于 { $at } 收到一份新的{ $form }（#{ $id }）。
mail-open-in-admin = 在管理后台打开
mail-preview = 预览
mail-receipt-keep = 请保留此邮件以备查。
mail-receipt-reference = 编号：#{ $id }
mail-receipt-subject = 我们已收到您的{ $form }（#{ $id }）
mail-receipt-text = 谢谢。这是您于 { $at } 发送到 { $site } 的{ $form }的回执。
mail-receipt-title = 回执 #{ $id }
mail-receipt-what = 您提交的内容
mail-received-at = 收到时间：{ $at }。
mail-reset-ignore = 如果这不是您的请求，请忽略此邮件：您的密码不会改变。
mail-reset-link-intro = 打开此链接设置新密码。链接可使用一次，{ $minutes } 分钟后过期：
mail-reset-subject = 重置您在 { $site } 的密码
mail-reset-text = 有人（希望是您本人）请求重置您在 { $site } 的账户密码。
mail-review-in-admin = 在管理后台审阅
mail-review-note = 对方的备注：{ $note }
mail-review-subject = 请求审阅：{ $title }
mail-review-text = { $who } 请您在发布前审阅{ $kind } { $title }。
mail-review-title = 请求审阅
mail-see-in-admin = 在管理后台查看
mail-sent-by = 发件方：{ $site }
mail-verify-button = 确认我的地址
mail-verify-subject = 确认您在 { $site } 的电子邮件地址
mail-verify-text = 请确认此电子邮件地址，以便登录 { $site }。
mail-verify-title = 确认您的电子邮件地址
mail-welcome-confirm = 请确认此电子邮件地址，以完成在 { $site } 创建账户。
mail-welcome-ignore = 如果账户不是您创建的，请忽略此邮件。
mail-welcome-ignore-remove = 如果账户不是您创建的，请忽略此邮件，或回复我们以将其删除。
mail-welcome-ready = 您在 { $site } 的账户已准备就绪。请在 { $url } 使用此电子邮件地址登录。
mail-welcome-ready-html = 您在 { $site } 的账户已准备就绪。
mail-welcome-reply-remove = 如果账户不是您创建的，请回复此邮件，我们会将其删除。
mail-welcome-subject = 欢迎来到 { $site }
mail-welcome-title = 欢迎
mail-welcome-with-address = 使用此电子邮件地址。

## Admin (the screens used most; the rest falls back to English)

admin-accounts = 账户
admin-action = 操作
admin-actions = 操作
admin-add-a-block = 添加区块
admin-add-block = 添加区块
admin-admin = 管理后台
admin-any = 任意
admin-anyone = 任何人
admin-api-tokens = API 令牌
admin-app-models = 应用模型
admin-apply-to-the-selected-items = 应用于所选项目
admin-approve-and-publish = 批准并发布
admin-audit-log = 变更日志
admin-cancel = 取消
admin-clear-the-filter = 清除筛选
admin-conflict = 在您编辑期间，{ $who } 保存了此项目（{ $type }）。
admin-conflict-same = 您的版本与当前版本的字段值相同。
admin-conflict-same-status = 您的版本与当前版本的字段值相同，但状态不同。
admin-conflict-versions = 您基于第 { $expected } 版编辑；当前是第 { $current } 版。没有内容被覆盖，您的修改仍保留在下方表单中。
admin-content = 内容
admin-control-room = 控制室
admin-created-by = 创建者
admin-current-version = 当前版本
admin-delete = 删除
admin-delete-history-kept = 其历史记录会保留。
admin-delete-page-removed = 其页面 { $url } 将从网站移除。
admin-delete-question = 删除{ $type } { $title }（第 { $version } 版，{ $status }）？
admin-draft = 草稿
admin-draft-not-on-site = 草稿：尚未在网站上。
admin-draft-not-on-the-site = 草稿（尚未在网站上）
admin-draft-send = 草稿：尚未在网站上。准备好后请提交审阅；有发布权限的人会查看。
admin-drafts = 草稿
admin-edit = 编辑
admin-export-as-csv = 导出为 CSV
admin-field = 字段
admin-forms = 表单
admin-history = 历史记录
admin-import-from-csv = 从 CSV 导入
admin-jobs = 任务
admin-list-caption =
    { $count ->
       *[other] { $count } 个项目（{ $type }），第 { $page } 页，共 { $pages } 页
    }
admin-media = 媒体
admin-move-down = 下移
admin-move-up = 上移
admin-new-item = 新建{ $type }
admin-next-page = 下一页
admin-no-blocks-yet = 还没有区块。
admin-no-items = 没有项目。
admin-no-items-match = 没有匹配的项目。
admin-none = （无）
admin-not-published = 未发布
admin-not-saved-because = 未保存：{ $why }。
admin-not-saved-fields = 未保存：请更正下方标出的字段。
admin-notice-approved = 已批准并发布。
admin-notice-created = 已创建。
admin-notice-deleted = 已删除。
admin-notice-restored = 已恢复。现在这是当前版本。
admin-notice-saved = 已保存。已发布的页面稍后会重新生成。
admin-notice-submitted = 已提交审阅。已通知审阅者。
admin-notice-returned = 已退回修改。已通知作者。
admin-notice-withdrawn = 已撤回审阅请求。
admin-on-the-site = 网站上
admin-orders = 订单
admin-preview = 以网站布局预览
admin-preview-draft = 以网站布局预览草稿
admin-previous-page = 上一页
admin-publish = 发布
admin-published = 已发布。
admin-publishing = 发布
admin-read-only = （只读）
admin-read-only-type = 您的角色可以阅读此项目（{ $type }），但不能修改。
admin-redirects = 重定向
admin-review = 审阅
admin-role-confirm = 用第二个凭据确认
admin-role-confirm-code = 或输入你的一个恢复码（用后作废）
admin-role-confirm-code-button = 用此代码确认
admin-role-confirm-host = 使用来自服务器终端的代码
admin-role-confirm-host-button = 用服务器代码确认
admin-role-confirm-host-code = 来自服务器终端的代码
admin-role-confirm-host-intro = 在服务器上该网站的文件夹中运行下面的命令。它会输出一个代码，只能在 { $minutes } 分钟内确认这一项更改，且只能用一次。所有管理员都会收到提醒。
admin-role-confirm-intro = 只有你这位管理员可以批准此项更改。请用一个不同于刚才所用的凭据来确认：另一个通行密钥；或者在使用通行密钥之后，使用你的一个恢复码或来自服务器终端的代码。
admin-role-confirm-passkey = 使用另一个通行密钥
admin-roles = 角色
admin-save = 保存
admin-save-my-version = 保存我的版本
admin-search-titles = 搜索标题
admin-select = 选择
admin-send-for-review = 提交审阅
admin-sent-by-who = ，提交者：{ $who }
admin-separate-terms-with-commas = 用逗号分隔各个术语。
admin-signed-in-as = 已登录：{ $name }（{ $email }）。
admin-signed-in-roles = 已登录：{ $name }（{ $email }），角色：{ $roles }。
admin-slug = 网址别名
admin-slug-empty = 留空则根据标题生成。
admin-slug-help = 页面地址的一部分。
admin-slug-moves = 修改它会移动页面。
admin-someone = 有人
admin-taxonomy = 分类
admin-title = 标题
admin-type = 类型
admin-unpublish = 取消发布
admin-updated = 更新时间
admin-upload-busy = 服务器现在无法接收该文件。稍后会自动重试。
admin-upload-cancel = 取消
admin-upload-cancelled = 上传已取消。
admin-upload-continue = 继续
admin-upload-detail = { $percent }%：已发送 { $sent }，共 { $total }
admin-upload-expired = 已发送的部分已不存在：未完成的上传只保留 24 小时。按“继续”从头发送该文件。
admin-upload-failed = 上传没有成功。按“继续”重试。已发送的部分会保留。
admin-upload-finishing = 已全部发送。服务器正在检查该文件。
admin-upload-full = 服务器现在没有空间存放该文件。请告知网站的管理人员。已发送的部分保留 24 小时：按“继续”重试。
admin-upload-large = 该文件太大。上限为 { $max } MB。
admin-upload-lost = 连接已断开。稍后会自动重试。
admin-upload-many = 未完成的上传太多。请一小时后再试。
admin-upload-offline = 仍然没有网络连接。已发送的部分保留 24 小时。恢复联网后请按“继续”。
admin-upload-original = 发送原图
admin-upload-original-help = 否则大照片会先在本设备上缩小，以节省时间和流量。
admin-upload-pause = 暂停
admin-upload-paused = 已暂停。已发送的部分保留 24 小时。
admin-upload-progress = 上传进度
admin-upload-refused = 服务器拒绝了该文件。文件必须是未损坏的 JPEG、PNG、GIF、WebP 或 PDF，图片最多 { $max } 百万像素。
admin-upload-sending = 正在上传。
admin-upload-sending-percent = 正在上传：{ $percent }%。
admin-upload-session = 你的会话已结束。请重新登录，并选择同一个文件继续。
admin-upload-shrinking = 正在缩小照片。
admin-upload-signin = 重新登录
admin-upload-smaller = 照片已缩小：{ $after }，原为 { $before }。
admin-upload-unreadable = 无法读取该文件。请重新选择。
admin-upload-waiting = 有一个上传尚未完成：已收到 { $percent }%。再次选择同一个文件即可继续。选择其他文件会开始新的上传。
admin-version = 版本
admin-version-status = 第 { $version } 版，{ $status }，更新于
admin-view-on-the-site = 在网站上查看
admin-view-site = 查看网站
admin-waiting-for-review = 等待审阅
admin-webhooks = Webhook
admin-your-changes-were-not-saved = 您的修改未保存
admin-your-roles-cannot-publish-or = （您的角色不能发布或取消发布）
admin-your-roles-do-not-show-any-content = 您的角色没有可见的内容类型。
admin-your-version = 您的版本
items = 项目
remove = 移除
status = 状态
status-draft = 草稿
status-published = 已发布

# The Site maintenance page (D039).
admin-maintenance = 网站维护
admin-maintenance-intro = 这些操作让网站保持良好状态。每项操作都以低优先级在后台运行，不会让网站停止服务，并记录在审计日志中。
admin-maintenance-rerender-all = 重新渲染所有页面
admin-maintenance-rerender-all-hint = 根据内容重新渲染每个已发布的页面并写入。
admin-maintenance-rerender-tags = 按标签重新渲染页面
admin-maintenance-rerender-tags-hint = 只重新渲染上次渲染时记录了这些缓存标签之一的页面。
admin-maintenance-tags = 缓存标签，用空格分隔（例如 c:article）
admin-maintenance-repair = 检查并修复已发布的文件
admin-maintenance-repair-hint = 将每个已发布的文件与发布时记录的内容比较，并重新写入缺失或损坏的文件。
admin-maintenance-reindex = 重建搜索索引和标签索引
admin-maintenance-reindex-hint = 根据内容重建搜索索引以及每个页面带有哪些标签的记录。只写入有差异的页面。
admin-maintenance-clear-caches = 清除渲染缓存
admin-maintenance-clear-caches-hint = 丢弃保存在内存中的页面片段，使其重新渲染。不会改动已发布的文件和 CDN。
admin-maintenance-run = 运行
admin-maintenance-continue = 继续
admin-maintenance-heavy = 需要用你的通行密钥确认。
admin-maintenance-start = 开始
admin-maintenance-confirm-hint = 在大型网站上可能需要一些时间。在此期间网站会继续提供页面。
admin-maintenance-last = 上次加入队列：{ $at }，由 { $who }：{ $status }
admin-maintenance-status-queued = 等待中
admin-maintenance-status-running = 运行中
admin-maintenance-status-done = 已完成
admin-maintenance-status-dead = 失败
admin-maintenance-status-gone = 已结束
admin-maintenance-queued = 已加入队列。它在后台运行；此页面会显示何时完成。
admin-maintenance-refused-busy = 它已在队列中或正在运行，因此没有再加入队列。
admin-maintenance-refused-cooling = 它刚运行过。{ $minutes } 分钟后可以再次运行。
admin-maintenance-refused-shedding = 服务器负载很高，维护已暂停，没有加入任何任务。请稍后再试。
admin-maintenance-refused-storage = 服务器存储空间几乎用尽，维护已暂停，没有加入任何任务。主机管理员可以腾出空间。
admin-maintenance-refused-tags = 请输入 1 到 20 个缓存标签，例如 c:article 或 i:article:3。
admin-maintenance-retry-dead = 重试失败的后台任务
admin-maintenance-retry-dead-hint = 每次尝试都失败的任务（例如一封邮件或一次 webhook 投递）可以重新加入队列，同一类型的任务一次全部加入。
admin-maintenance-no-dead = 没有失败的后台任务。
admin-maintenance-dead-count = 失败：{ $n }
admin-maintenance-retry-kind = 全部重试（{ $kind }）：{ $n }
admin-maintenance-kind-webhook = Webhook 投递
admin-maintenance-dead-changed = 自你打开此页面以来，此类型的失败任务已有变化。请核对新的数量后再次确认。
admin-maintenance-cdn-purge = 按标签清除 CDN 缓存
admin-maintenance-cdn-purge-hint = 请求 CDN 丢弃带有这些缓存标签之一的页面副本，让访客获得新的副本。不会改动已发布的文件。
admin-maintenance-last-ok = 上次成功运行完成于 { $at }：
admin-maintenance-did-checked = 已检查的文件：{ $n }
admin-maintenance-did-repaired = 已修复的文件：{ $n }
admin-maintenance-did-unknown = 此存储无法读回的文件：{ $n }
admin-maintenance-did-rendered = 已重新渲染的页面：{ $n }
admin-maintenance-did-deleted = 已移除的页面：{ $n }
admin-maintenance-did-indexed = 已为搜索建立索引的文档：{ $n }
admin-maintenance-did-retried = 已重新加入队列的任务：{ $n }
admin-maintenance-did-purged = 已清除的标签：{ $n }

## Translation status (/admin/translations/)
admin-translations = 翻译
admin-tr-forbidden = 查看翻译状态：需要多语言网站，并有权查看可翻译的类型
admin-tr-intro = 每个数字是该语言中处于该状态的{ $source }条目数。选择一个即可列出。
admin-tr-by-language = 按语言
admin-tr-list = 条目及其翻译
admin-tr-language = 语言
admin-tr-all-languages = 所有语言
admin-tr-type = 内容类型
admin-tr-state = 状态
admin-tr-all-states = 所有状态
admin-tr-filter = 显示
admin-tr-open = 打开“{ $title }”的翻译
admin-tr-edit-translation = 编辑翻译
admin-tr-pages = 列表分页
admin-tr-newer = 较新
admin-tr-older = 较旧
admin-tr-none = 没有符合条件的条目。
admin-tr-state-missing = 缺失
admin-tr-state-draft = 草稿
admin-tr-state-out-of-date = 已过时
admin-tr-state-up-to-date = 最新

## Second factors and sessions per role

second-factor-title = 还差一步：第二重验证
second-factor-intro = 您的角色需要不止一种方式来证明是您本人。请添加通行密钥以继续。您尚未登录。
second-factor-prove = 您的角色需要第二重验证。请使用您的通行密钥以继续。您尚未登录。
second-factor-add-passkey = 添加通行密钥
second-factor-totp = 或使用身份验证器应用中的验证码，并配合您的密码
sessions-title = 您的登录位置
sessions-intro = 如果有您不认识的会话，请将其结束，并更换您的登录方式。
sessions-this-one = 此浏览器
sessions-other = 其他会话
sessions-unknown-browser = 未知浏览器
sessions-address = 地址 { $ip }
sessions-times = 始于 { $from }，上次使用 { $seen }
sessions-end = 结束此会话
sessions-end-one = 结束始于 { $from } 的会话
sessions-end-others = 结束所有其他会话
sessions-end-all = 结束所有会话
sessions-ended = 会话已结束。
sessions-others-ended = 您的所有其他会话均已结束。
sessions-none = 没有任何登录会话。
admin-notice-sessions-ended = 会话已结束。
admin-role-policy = 各角色的登录规则
admin-role-policy-hint = 每个角色登录时需要什么，以及会话持续多久。没有角色的账户遵循成员的规则。
admin-role-policy-for = 登录规则：{ $role }
admin-role-policy-passkey = 保存前，您需要在最近几分钟内用通行密钥验证过。
admin-role-policy-confirm = 先用通行密钥验证
admin-role-policy-privileged = 始终需要通行密钥。
admin-role-policy-missing = 尚无第二重验证的账户：{ $missing } / { $accounts }。
admin-role-policy-second-factor = 要求第二重验证
admin-role-policy-second-factor-hint = 通行密钥；如果本网站允许密码，也可以是密码加身份验证器应用的验证码。通过电子邮件发送的验证码和登录提供商自己的检查不算。没有第二重验证的账户将在下一次请求时添加。
admin-role-policy-session = 会话最长时间（分钟）
admin-role-policy-idle = 无活动的最长时间（分钟）
admin-role-policy-max = 同时存在的最多会话数
admin-role-policy-empty-any = 留空表示不限制。超出时，最早的会话会结束。
admin-role-policy-empty-host = 留空则使用服务器自身的限制：{ $max }。
admin-role-policy-at-once = 更严格的规则也适用于当前已登录的人，在其下一次请求时生效。
admin-role-policy-on = 要求第二重验证。
admin-role-policy-off = 不要求第二重验证。
admin-security-policy-saved = 规则已保存。此更改已记入审计日志。
admin-no-account-with-address = 没有账户使用该地址。请输入完整地址。
