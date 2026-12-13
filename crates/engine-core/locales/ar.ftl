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
