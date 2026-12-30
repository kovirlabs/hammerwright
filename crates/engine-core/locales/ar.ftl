### MACHINE-DRAFTED FIRST PASS: drafted by a machine and not yet reviewed
### by a fluent speaker. Review it before relying on it (DECISIONS.md,
### "Internationalisation"; docs: "Languages").
### نص Hammerwright بالعربية: عيّنة صغيرة تثبت مسار الكتابة من اليمين إلى
### اليسار (dir="rtl"): روابط الصفحات، وتسجيل الدخول، والتنقّل في لوحة
### الإدارة وصفحتها الأولى. ما ينقص هنا يظهر بالإنجليزية ويذكره
### `engine doctor` (DECISIONS.md, "Internationalisation").
### Arabic has six plural categories: zero, one, two, few, many, other.

-brand = Hammerwright

## Site pages

skip-to-content = انتقل إلى المحتوى
not-found-title = الصفحة غير موجودة
not-found-text = لا توجد صفحة على هذا العنوان. ربما نُقلت، أو أن الرابط مكتوب خطأً.
not-found-home = اذهب إلى الصفحة الرئيسية
nav-main = الرئيسي
menu = القائمة
pagination = الصفحات
pagination-newer = → الأحدث
pagination-older = الأقدم ←
search = بحث
search-results =
    { $count ->
        [zero] لا نتائج لـ«{ $query }»
        [one] نتيجة واحدة لـ«{ $query }»
        [two] نتيجتان لـ«{ $query }»
        [few] { $count } نتائج لـ«{ $query }»
        [many] { $count } نتيجة لـ«{ $query }»
       *[other] { $count } نتيجة لـ«{ $query }»
    }

## Account pages

sign-in = تسجيل الدخول
sign-out = تسجيل الخروج
email-address = البريد الإلكتروني
password = كلمة المرور
forgot-password = هل نسيت كلمة المرور؟
create-account = إنشاء حساب
account-admin = الإدارة
account-deleted-person = حساب محذوف

## Errors

unavailable-title = غير متاح مؤقتًا
unavailable-text = { $what } غير متاح الآن. بقية الموقع يعمل.

## Admin

admin-admin = الإدارة
admin-content = المحتوى
admin-role-confirm = التأكيد ببيانات اعتماد ثانية
admin-role-confirm-code = أو اكتب أحد رموز الاسترداد الخاصة بك (يُستهلك بعد استخدامه)
admin-role-confirm-code-button = التأكيد بالرمز
admin-role-confirm-host = برمز من سطر أوامر الخادم
admin-role-confirm-host-button = التأكيد برمز الخادم
admin-role-confirm-host-code = رمز من سطر أوامر الخادم
admin-role-confirm-host-intro = في مجلد الموقع على الخادم، شغّل الأمر أدناه. يطبع رمزًا يؤكد هذا التغيير وحده، مرة واحدة، خلال { $minutes } دقيقة. يُنبَّه جميع المسؤولين.
admin-role-confirm-intro = أنت المسؤول الوحيد الذي يمكنه الموافقة على هذا. أكّده ببيانات اعتماد غير التي استخدمتها للتو: مفتاح مرور آخر، أو بعد مفتاح مرور، أحد رموز الاسترداد الخاصة بك أو رمز من سطر أوامر الخادم.
admin-role-confirm-passkey = استخدام مفتاح مرور آخر
admin-type = النوع
admin-drafts = المسودّات
admin-actions = الإجراءات
admin-upload-busy = لا يستطيع الخادم استقبال الملف الآن. ستُعاد المحاولة قريبًا.
admin-upload-cancel = إلغاء
admin-upload-cancelled = أُلغي الرفع.
admin-upload-continue = متابعة
admin-upload-detail = { $percent }%: أُرسل { $sent } من { $total }
admin-upload-expired = الجزء الذي أُرسل من قبل لم يعد موجودًا: يُحتفظ بعمليات الرفع غير المكتملة 24 ساعة. اضغط «متابعة» لإرسال الملف من البداية.
admin-upload-failed = لم ينجح الرفع. اضغط «متابعة» للمحاولة مرة أخرى. ما أُرسل حتى الآن محفوظ.
admin-upload-finishing = أُرسل كل شيء. يتحقق الخادم من الملف.
admin-upload-full = لا توجد مساحة على الخادم لهذا الملف الآن. أخبر الشخص الذي يدير الموقع. ما أُرسل حتى الآن محفوظ 24 ساعة: اضغط «متابعة» للمحاولة مرة أخرى.
admin-upload-large = هذا الملف كبير جدًا. الحد { $max } ميغابايت.
admin-upload-lost = انقطع الاتصال. ستُعاد المحاولة قريبًا.
admin-upload-many = توجد عمليات رفع غير مكتملة كثيرة جدًا. حاول مرة أخرى بعد ساعة.
admin-upload-offline = لا يوجد اتصال بعد. ما أُرسل حتى الآن محفوظ 24 ساعة. اضغط «متابعة» عندما يعود الاتصال.
admin-upload-original = إرسال الأصل
admin-upload-original-help = وإلا تُصغَّر الصور الكبيرة أولًا على هذا الجهاز، مما يوفر الوقت والبيانات.
admin-upload-pause = إيقاف مؤقت
admin-upload-paused = متوقف مؤقتًا. ما أُرسل حتى الآن محفوظ 24 ساعة.
admin-upload-progress = تقدّم الرفع
admin-upload-refused = رفض الخادم هذا الملف. يجب أن يكون JPEG أو PNG أو GIF أو WebP أو PDF غير تالف، ويمكن أن تحتوي الصورة على { $max } مليون بكسل على الأكثر.
admin-upload-sending = جارٍ الرفع.
admin-upload-sending-percent = جارٍ الرفع: { $percent }%.
admin-upload-session = انتهت جلستك. سجّل الدخول مرة أخرى واختر الملف نفسه للمتابعة.
admin-upload-shrinking = جارٍ تصغير الصورة.
admin-upload-signin = تسجيل الدخول مرة أخرى
admin-upload-smaller = صُغّرت الصورة: { $after } بدلًا من { $before }.
admin-upload-unreadable = تعذّرت قراءة هذا الملف. اختره مرة أخرى.
admin-upload-waiting = يوجد رفع لم يكتمل: وصل { $percent }%. اختر الملف نفسه مرة أخرى للمتابعة. اختيار ملف آخر يبدأ رفعًا جديدًا.
admin-view-site = عرض الموقع
admin-accounts = الحسابات
admin-roles = الأدوار
admin-media = الوسائط
admin-audit-log = سجلّ التغييرات
admin-control-room = غرفة التحكم
admin-new-item = { $type } جديد
admin-signed-in-as = تم تسجيل الدخول باسم { $name } ({ $email }).
admin-signed-in-roles = تم تسجيل الدخول باسم { $name } ({ $email })، الأدوار: { $roles }.
items = العناصر

# The Site maintenance page (D039).
admin-maintenance = صيانة الموقع
admin-maintenance-intro = تحافظ هذه الإجراءات على سلامة الموقع. يعمل كل منها في الخلفية بأولوية منخفضة، ولا يمكنه إيقاف الموقع، ويُسجَّل في سجل التدقيق.
admin-maintenance-rerender-all = إعادة إنشاء كل الصفحات
admin-maintenance-rerender-all-hint = يُنشئ كل صفحة منشورة من جديد من المحتوى ويكتبها.
admin-maintenance-rerender-tags = إعادة إنشاء الصفحات حسب الوسم
admin-maintenance-rerender-tags-hint = يُعيد إنشاء الصفحات التي سجّل آخر إنشاء لها أحد وسوم التخزين المؤقت هذه فقط.
admin-maintenance-tags = وسوم التخزين المؤقت، مفصولة بمسافات (مثل c:article)
admin-maintenance-repair = فحص الملفات المنشورة وإصلاحها
admin-maintenance-repair-hint = يقارن كل ملف منشور بما سُجّل عند نشره، ويكتب من جديد الملفات المفقودة أو التالفة.
admin-maintenance-reindex = إعادة بناء فهرسَي البحث والوسوم
admin-maintenance-reindex-hint = يبني من المحتوى فهرس البحث وسجلّ وسوم كل صفحة من جديد. لا تُكتب إلا الصفحات المختلفة.
admin-maintenance-clear-caches = مسح ذاكرة الإنشاء المؤقتة
admin-maintenance-clear-caches-hint = يتخلّص من أجزاء الصفحات المحفوظة في الذاكرة لتُنشأ من جديد. لا تُمسّ الملفات المنشورة ولا شبكة توصيل المحتوى.
admin-maintenance-run = تشغيل
admin-maintenance-continue = متابعة
admin-maintenance-heavy = يطلب منك التأكيد بمفتاح المرور.
admin-maintenance-start = بدء
admin-maintenance-confirm-hint = قد يستغرق هذا وقتًا في موقع كبير. يواصل الموقع تقديم صفحاته في أثناء ذلك.
admin-maintenance-last = آخر إضافة إلى الطابور { $at } بواسطة { $who }: { $status }
admin-maintenance-status-queued = في الانتظار
admin-maintenance-status-running = قيد التشغيل
admin-maintenance-status-done = تم
admin-maintenance-status-dead = فشل
admin-maintenance-status-gone = انتهى
admin-maintenance-queued = أُضيف إلى الطابور. يعمل في الخلفية، وتعرض هذه الصفحة متى ينتهي.
admin-maintenance-refused-busy = إنه في الطابور أو قيد التشغيل بالفعل، فلم يُضف شيء آخر.
admin-maintenance-refused-cooling = شُغّل قبل قليل. يمكنك تشغيله من جديد بعد { $minutes } دقيقة.
admin-maintenance-refused-shedding = الخادم تحت حمل كبير، لذا الصيانة متوقفة مؤقتًا ولم يُضف شيء إلى الطابور. حاول لاحقًا.
admin-maintenance-refused-storage = مساحة التخزين في الخادم توشك على النفاد، لذا الصيانة متوقفة مؤقتًا ولم يُضف شيء إلى الطابور. يمكن لمسؤول الاستضافة توفير مساحة.
admin-maintenance-refused-tags = أدخل من 1 إلى 20 وسمًا للتخزين المؤقت، مثل c:article أو i:article:3.
admin-maintenance-retry-dead = إعادة محاولة المهام الخلفية الفاشلة
admin-maintenance-retry-dead-hint = يمكن إعادة المهام التي فشلت في كل المحاولات، مثل رسالة بريد أو تسليم webhook، إلى الطابور، كل مهام النوع الواحد معًا.
admin-maintenance-no-dead = لم تفشل أي مهمة خلفية.
admin-maintenance-dead-count = الفاشلة: { $n }
admin-maintenance-retry-kind = إعادة محاولة الكل ({ $kind }): { $n }
admin-maintenance-kind-webhook = تسليمات webhook
admin-maintenance-dead-changed = تغيّرت المهام الفاشلة من هذا النوع منذ فتحت هذه الصفحة. راجع العدد الجديد وأكّد من جديد.
admin-maintenance-cdn-purge = مسح شبكة توصيل المحتوى حسب الوسم
admin-maintenance-cdn-purge-hint = يطلب من شبكة توصيل المحتوى التخلّص من نسخها للصفحات التي تحمل أحد وسوم التخزين المؤقت هذه، ليحصل الزوار على نسخ جديدة. لا تُمسّ الملفات المنشورة.
admin-maintenance-last-ok = انتهى آخر تشغيل ناجح { $at }:
admin-maintenance-did-checked = الملفات التي فُحصت: { $n }
admin-maintenance-did-repaired = الملفات التي أُصلحت: { $n }
admin-maintenance-did-unknown = الملفات التي تعذّر على هذا التخزين قراءتها من جديد: { $n }
admin-maintenance-did-rendered = الصفحات التي أُنشئت من جديد: { $n }
admin-maintenance-did-deleted = الصفحات التي أُزيلت: { $n }
admin-maintenance-did-indexed = المستندات التي فُهرست للبحث: { $n }
admin-maintenance-did-retried = المهام التي أُعيدت إلى الطابور: { $n }
admin-maintenance-did-purged = الوسوم التي مُسحت: { $n }

## Translation status (/admin/translations/)
admin-translations = الترجمات
admin-tr-forbidden = عرض حالة الترجمات: يلزم موقع بأكثر من لغة وصلاحية عرض نوع قابل للترجمة
admin-tr-intro = كل رقم هو عدد العناصر بلغة { $source } في تلك الحالة في هذه اللغة. اختر رقمًا لعرضها.
admin-tr-by-language = حسب اللغة
admin-tr-list = العناصر وترجماتها
admin-tr-language = اللغة
admin-tr-all-languages = كل اللغات
admin-tr-type = نوع المحتوى
admin-tr-state = الحالة
admin-tr-all-states = كل الحالات
admin-tr-filter = عرض
admin-tr-open = فتح ترجمات { $title }
admin-tr-edit-translation = تحرير الترجمة
admin-tr-pages = صفحات القائمة
admin-tr-newer = الأحدث
admin-tr-older = الأقدم
admin-tr-none = لا توجد عناصر مطابقة.
admin-tr-state-missing = مفقودة
admin-tr-state-draft = مسودة
admin-tr-state-out-of-date = قديمة
admin-tr-state-up-to-date = محدّثة

## Second factors and sessions per role

second-factor-title = خطوة أخرى: عامل تحقق ثانٍ
second-factor-intro = يحتاج دورك إلى أكثر من طريقة لإثبات هويتك. أضف مفتاح مرور للمتابعة. لم يكتمل تسجيل دخولك بعد.
second-factor-prove = يحتاج دورك إلى عامل تحقق ثانٍ. استخدم مفتاح المرور للمتابعة. لم يكتمل تسجيل دخولك بعد.
second-factor-add-passkey = إضافة مفتاح مرور
second-factor-totp = أو استخدم رمزًا من تطبيق مصادقة مع كلمة المرور
sessions-title = أماكن تسجيل دخولك
sessions-intro = إذا لم تتعرّف على إحدى هذه الجلسات، فأنهِها وغيّر طريقة تسجيل دخولك.
sessions-this-one = هذا المتصفح
sessions-other = جلسة أخرى
sessions-unknown-browser = متصفح غير معروف
sessions-address = العنوان { $ip }
sessions-times = منذ { $from }، آخر استخدام { $seen }
sessions-end = إنهاء هذه الجلسة
sessions-end-one = إنهاء الجلسة التي بدأت { $from }
sessions-end-others = إنهاء كل الجلسات الأخرى
sessions-end-all = إنهاء كل الجلسات
sessions-ended = انتهت الجلسة.
sessions-others-ended = انتهت كل جلساتك الأخرى.
sessions-none = لا توجد جلسات مفتوحة.
admin-notice-sessions-ended = انتهت الجلسات.
admin-role-policy = قواعد تسجيل الدخول لكل دور
admin-role-policy-hint = ما يحتاجه كل دور لتسجيل الدخول ومدة جلساته. يتبع الحساب الذي لا دور له قواعد الأعضاء.
admin-role-policy-for = قواعد تسجيل الدخول: { $role }
admin-role-policy-passkey = يتطلب الحفظ أن تكون قد تحققت بمفتاح المرور خلال الدقائق القليلة الماضية.
admin-role-policy-confirm = تحقّق بمفتاح المرور أولًا
admin-role-policy-privileged = يحتاج دائمًا إلى مفتاح مرور.
admin-role-policy-missing = الحسابات التي ليس لها عامل تحقق ثانٍ بعد: { $missing } من { $accounts }.
admin-role-policy-second-factor = طلب عامل تحقق ثانٍ
admin-role-policy-second-factor-hint = مفتاح مرور، أو كلمة مرور مع رمز من تطبيق مصادقة إذا كان هذا الموقع يسمح بكلمات المرور. لا تُحتسب الرموز المرسلة بالبريد الإلكتروني ولا عمليات التحقق لدى مزوّد تسجيل الدخول. تضيفه الحسابات التي لا تملكه عند طلبها التالي.
admin-role-policy-session = أطول مدة للجلسة، بالدقائق
admin-role-policy-idle = أطول مدة دون نشاط، بالدقائق
admin-role-policy-max = أكبر عدد من الجلسات في وقت واحد
admin-role-policy-empty-any = اتركه فارغًا لعدم وضع حد. عند تجاوزه تنتهي أقدم جلسة.
admin-role-policy-empty-host = اتركه فارغًا لاستخدام حد الخادم نفسه، { $max }.
admin-role-policy-at-once = تسري القاعدة الأشد أيضًا على من سجّلوا دخولهم الآن، عند طلبهم التالي.
admin-role-policy-on = عامل التحقق الثاني مطلوب.
admin-role-policy-off = عامل التحقق الثاني غير مطلوب.
admin-security-policy-saved = حُفظت القواعد. التغيير مسجّل في سجل التدقيق.
admin-no-account-with-address = لا يوجد حساب بهذا العنوان. اكتب العنوان كاملًا.
