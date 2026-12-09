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
admin-type = النوع
admin-drafts = المسودّات
admin-actions = الإجراءات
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
