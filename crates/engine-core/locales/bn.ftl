### বাংলায় Hammerwright-এর লেখা।
### MACHINE-DRAFTED FIRST PASS: drafted by a machine and not yet reviewed
### by a fluent speaker. Review it before relying on it (DECISIONS.md,
### "Internationalisation"; docs: "Languages").
### Covers the visitors' pages, account pages, mail, errors and the
### admin's main screens; anything missing is shown in English and listed
### by `engine doctor`. Bengali plural categories: one (0, 1 and fractions
### below 1) and other. Wording uses the polite “আপনি”.

-brand = Hammerwright

## Site pages

all = সব
breadcrumb = পৃষ্ঠার পথ
browse = ব্রাউজ করুন
built-with = যা দিয়ে তৈরি
chart = চার্ট
clear = মুছুন
close = বন্ধ করুন
data = ডেটা
filter = ফিল্টার
filter-by = { $vocabulary } অনুযায়ী ফিল্টার করুন
form-back = ফিরে যান
form-choose = বেছে নিন…
form-required = (আবশ্যক)
form-step-done = (সম্পন্ন)
form-steps = ধাপ
gallery = গ্যালারি
get-started = শুরু করুন
home-latest = সর্বশেষ
label = লেবেল
leave-empty = এটি খালি রাখুন
menu = মেনু
nav-main = প্রধান
next = পরবর্তী
not-found-home = হোম পৃষ্ঠায় যান
not-found-text = এই ঠিকানায় কোনো পৃষ্ঠা নেই। হয়তো এটি সরানো হয়েছে, অথবা লিঙ্কটি ভুল লেখা হয়েছে।
not-found-title = পৃষ্ঠা পাওয়া যায়নি
nothing-to-show = দেখানোর মতো কিছু নেই।
nothing-yet = এখানে এখনও কিছু নেই।
on-this-page = এই পৃষ্ঠায়
open = খুলুন
open-as-page = (পৃষ্ঠা হিসেবে খুলুন)
page-of = পৃষ্ঠা { $page }, মোট { $pages }
pagination = পৃষ্ঠাগুলি
pagination-newer = ← নতুন
pagination-older = পুরোনো →
previous = আগের
previous-and-next = আগের ও পরের
related = সম্পর্কিত
search = খুঁজুন
search-more = আরও ফলাফল
search-needs-js = এই সাইটে খোঁজার জন্য JavaScript দরকার।
search-pages = ফলাফলের পৃষ্ঠা
search-previous = আগের ফলাফল
search-results =
    { $count ->
        [0] “{ $query }”-এর জন্য কোনো ফলাফল নেই
        [one] “{ $query }”-এর জন্য { $count }টি ফলাফল
       *[other] “{ $query }”-এর জন্য { $count }টি ফলাফল
    }
search-try-other = অন্য বা কম শব্দ দিয়ে চেষ্টা করুন।
skip-to-content = মূল বিষয়ে যান
table-none = কিছু নেই
table-range = { $total }টির মধ্যে { $first }–{ $last }
value = মান

## Account pages

account-admin = অ্যাডমিন
account-deleted-person = মুছে ফেলা অ্যাকাউন্ট
account-profile = প্রোফাইল
ask-new-link = নতুন লিঙ্ক চান
back-to-sign-in = সাইন ইনে ফিরে যান
change-password = পাসওয়ার্ড পরিবর্তন করুন
change-your-password = আপনার পাসওয়ার্ড পরিবর্তন করুন
check-email = আপনার ইমেল দেখুন
confirm-link-invalid = এই নিশ্চিতকরণ লিঙ্কটি বৈধ নয়: এটি আগেই ব্যবহার করা হয়েছে বা এর মেয়াদ শেষ হয়ে গেছে। নতুন লিঙ্ক পেতে সাইন ইন করুন।
continue = চালিয়ে যান
create-account = একটি অ্যাকাউন্ট তৈরি করুন
create-account-button = অ্যাকাউন্ট তৈরি করুন
current-password = বর্তমান পাসওয়ার্ড
email-address = ইমেল ঠিকানা
forgot-password = পাসওয়ার্ড ভুলে গেছেন?
form-expired = ফর্মের মেয়াদ শেষ
form-expired-text = এই ফর্মটি গ্রহণ করা হয়নি: এতে নিরাপত্তা টোকেন নেই, টোকেনটি পুরোনো হয়ে গেছে, অথবা এটি অন্য কোনো সাইট থেকে পাঠানো হয়েছে। ফিরে যান, পৃষ্ঠাটি আবার লোড করুন এবং আবার চেষ্টা করুন।
form-not-accepted = এই ফর্মটি গ্রহণ করা হয়নি।
have-account = আগে থেকেই অ্যাকাউন্ট আছে?
link-not-valid = লিঙ্কটি বৈধ নয়
login-invalid = ইমেল ঠিকানা বা পাসওয়ার্ড সঠিক নয়।
login-limited = অনেকবার চেষ্টা ব্যর্থ হয়েছে। ১৫ মিনিট অপেক্ষা করে আবার চেষ্টা করুন, অথবা আপনার পাসওয়ার্ড রিসেট করুন।
mail-reset-button = নতুন পাসওয়ার্ড বেছে নিন
name = নাম
new-password = নতুন পাসওয়ার্ড
new-password-again = আবার নতুন পাসওয়ার্ড
notice-logout = আপনি সাইন আউট করেছেন।
notice-name = আপনার নাম সংরক্ষণ করা হয়েছে।
notice-oidc-already = এই সাইন-ইনটি আগে থেকেই আপনার অ্যাকাউন্টের সঙ্গে যুক্ত ছিল।
notice-oidc-last = বিচ্ছিন্ন করা হয়নি: আপনার অ্যাকাউন্টে কোনো পাসওয়ার্ড নেই, তাই সাইন ইন করার এটিই একমাত্র উপায়। আগে একটি পাসওয়ার্ড সেট করুন (সাইন-ইন পৃষ্ঠায় “পাসওয়ার্ড ভুলে গেছেন?” ব্যবহার করুন)।
notice-oidc-linked = সাইন-ইন প্রদানকারী আপনার অ্যাকাউন্টের সঙ্গে যুক্ত হয়েছে।
notice-oidc-unlinked = সাইন-ইন প্রদানকারী বিচ্ছিন্ন করা হয়েছে।
notice-password = আপনার পাসওয়ার্ড পরিবর্তন করা হয়েছে। অন্যান্য ডিভাইস থেকে সাইন আউট করা হয়েছে।
notice-preferences = আপনার ভাষা ও সময় অঞ্চল সংরক্ষণ করা হয়েছে।
notice-reset = আপনার পাসওয়ার্ড পরিবর্তন করা হয়েছে। নতুন পাসওয়ার্ড দিয়ে সাইন ইন করুন।
notice-totp-off = দুই-ধাপের সাইন-ইন বন্ধ আছে।
notice-totp-on = দুই-ধাপের সাইন-ইন চালু আছে।
notice-verified = আপনার ইমেল ঠিকানা নিশ্চিত হয়েছে। চালিয়ে যেতে সাইন ইন করুন।
or-sign-in-with = অথবা এর মাধ্যমে সাইন ইন করুন
password = পাসওয়ার্ড
password-help-words = কমপক্ষে ১২টি অক্ষর। কয়েকটি সম্পর্কহীন শব্দ দিয়ে ভালো পাসওয়ার্ড হয়।
password-length-help = কমপক্ষে ১২টি অক্ষর।
profile-language = ভাষা
profile-language-heading = ভাষা ও সময় অঞ্চল
profile-language-help = এই পৃষ্ঠাগুলির ও সাইট আপনাকে যে ইমেল পাঠায় তার ভাষা, এবং যে সময় অঞ্চলে সময় দেখানো হয়।
profile-save-language = ভাষা ও সময় অঞ্চল সংরক্ষণ করুন
profile-site-default = সাইটের ডিফল্ট
profile-this = এটি
profile-time-zone = সময় অঞ্চল
profile-time-zone-help = সময় অঞ্চলের নাম, যেমন Asia/Dhaka বা America/New_York; সাইটেরটি ব্যবহার করতে খালি রাখুন।
profile-time-zone-unknown = এই নামে কোনো সময় অঞ্চল নেই।
register-limited = সম্প্রতি আপনার নেটওয়ার্ক থেকে অনেক বেশি অ্যাকাউন্ট তৈরি করা হয়েছে। পরে আবার চেষ্টা করুন।
reset-link-invalid = এই পাসওয়ার্ড রিসেট লিঙ্কটি অবৈধ, আগেই ব্যবহার করা হয়েছে, অথবা এর মেয়াদ শেষ হয়ে গেছে।
reset-sent = এই ঠিকানার কোনো অ্যাকাউন্ট থাকলে, নতুন পাসওয়ার্ড বেছে নেওয়ার একটি লিঙ্ক পাঠানো হচ্ছে। এটি একবারই, এক ঘণ্টার জন্য কাজ করে।
reset-your-password = আপনার পাসওয়ার্ড রিসেট করুন
save-name = নাম সংরক্ষণ করুন
send-reset-link = রিসেট লিঙ্ক পাঠান
set-password = পাসওয়ার্ড সেট করুন
sign-in = সাইন ইন করুন
sign-in-with = { $provider } দিয়ে সাইন ইন করুন
sign-out = সাইন আউট করুন
sso-heading = সাইন-ইন প্রদানকারী
sso-last = আপনার অ্যাকাউন্টে কোনো পাসওয়ার্ড নেই: অন্তত একটি প্রদানকারী যুক্ত রাখুন, অথবা সাইন-ইন পৃষ্ঠায় “পাসওয়ার্ড ভুলে গেছেন?” দিয়ে পাসওয়ার্ড সেট করুন।
sso-link = { $provider } যুক্ত করুন
sso-linked = যুক্ত
sso-no-longer-offered = এই সাইট এটি আর দেয় না
sso-not-linked = যুক্ত নয়।
sso-text = এখানকার পাসওয়ার্ড ছাড়াই, আপনার অন্য কোনো অ্যাকাউন্ট দিয়ে সাইন ইন করুন।
sso-unlink = { $provider } বিচ্ছিন্ন করুন
this-password = এই পাসওয়ার্ড
totp-code = অ্যাপের কোড
totp-code-app = আপনার অথেনটিকেটর অ্যাপের কোড
totp-heading = দুই-ধাপের সাইন-ইন
totp-key = কী:
totp-limited = অনেকবার চেষ্টা ব্যর্থ হয়েছে। ১৫ মিনিট অপেক্ষা করে আবার সাইন ইন করুন।
totp-off-text = বন্ধ আছে। চালু করতে, একটি অথেনটিকেটর অ্যাপ দিয়ে এই কোডটি স্ক্যান করুন (অথবা কী-টি হাতে যোগ করুন, সময়-ভিত্তিক), তারপর অ্যাপে দেখানো কোডটি লিখুন।
totp-on-text = চালু আছে। সাইন ইন করার সময় আপনার অথেনটিকেটর অ্যাপের একটি কোড চাওয়া হয়।
totp-password-to-off = বন্ধ করতে আপনার পাসওয়ার্ড
totp-qr-caption = আপনার দুই-ধাপের কী সহ QR কোড
totp-the-code = কোড
totp-turn-off = দুই-ধাপের সাইন-ইন বন্ধ করুন
totp-turn-on = দুই-ধাপের সাইন-ইন চালু করুন
totp-unavailable = বন্ধ আছে। এই সাইটে দুই-ধাপের সাইন-ইন এখনও পাওয়া যায় না।
totp-wrong = কোডটি সঠিক নয়। আপনার অ্যাপের বর্তমান কোডটি ব্যবহার করুন।
your-name = আপনার নাম
your-profile = আপনার প্রোফাইল

## Errors

no-such-page = এমন কোনো পৃষ্ঠা নেই।
not-found = পাওয়া যায়নি
server-error-text = সার্ভার এই অনুরোধটি সম্পূর্ণ করতে পারেনি। একটু পরে আবার চেষ্টা করুন।
something-wrong = কিছু একটা ভুল হয়েছে
unavailable-retry =
    { $unit ->
        [moment] অনুগ্রহ করে একটু পরে আবার চেষ্টা করুন।
        [seconds] অনুগ্রহ করে প্রায় { $n } সেকেন্ড পরে আবার চেষ্টা করুন।
       *[minutes] অনুগ্রহ করে প্রায় { $n } মিনিট পরে আবার চেষ্টা করুন।
    }
unavailable-text = { $what } এখন পাওয়া যাচ্ছে না। সাইটের বাকি অংশ কাজ করছে।
unavailable-title = সাময়িকভাবে পাওয়া যাচ্ছে না
unavailable-what =
    { $compartment ->
        [health] স্বাস্থ্য পরীক্ষা
        [sign-in] সাইন ইন
        [forms] এই ফর্ম পাঠানো
        [payments] দোকান
        [search] খোঁজা
        [realtime] লাইভ আপডেট
        [api] API
        [editing] সম্পাদনা
        [jobs] পটভূমির কাজ
        [mail] ইমেল পাঠানো
        [webhooks] Webhooks
        [sharing] ফিড ও সোশ্যাল কার্ড
       *[other] এই পৃষ্ঠা
    }

## Mail

mail-copy-link = অথবা এই ঠিকানাটি আপনার ব্রাউজারে কপি করুন: { $link }
mail-decision-approved-text = { $who } { $kind } { $title } অনুমোদন করে প্রকাশ করেছেন।
mail-decision-back-text = { $who } { $kind } { $title } পরিবর্তনের জন্য ফেরত পাঠিয়েছেন।
mail-decision-changes = পরিবর্তনের অনুরোধ
mail-decision-note = মন্তব্য: { $note }
mail-decision-published = প্রকাশিত
mail-hello = নমস্কার,
mail-hello-name = নমস্কার { $name },
mail-ignore = আপনি যদি এটি না চেয়ে থাকেন, তাহলে এই বার্তাটি উপেক্ষা করুন।
mail-link-once = লিঙ্কটি একবারই কাজ করে এবং { $minutes } মিনিটে এর মেয়াদ শেষ হয়।
mail-link-once-hours = লিঙ্কটি একবারই কাজ করে এবং { $hours } ঘণ্টায় এর মেয়াদ শেষ হয়
mail-notify-subject = নতুন { $form } #{ $id }
mail-notify-text = { $at } তারিখে { $site }-এ একটি নতুন { $form } এসেছে (#{ $id })।
mail-open-in-admin = অ্যাডমিনে এটি খুলুন
mail-preview = প্রিভিউ
mail-receipt-keep = আপনার রেকর্ডের জন্য এই বার্তাটি রেখে দিন।
mail-receipt-reference = রেফারেন্স: #{ $id }
mail-receipt-subject = আমরা আপনার { $form } পেয়েছি (#{ $id })
mail-receipt-text = ধন্যবাদ। { $at } তারিখে আপনি { $site }-এ যে { $form } পাঠিয়েছেন, এটি তার রসিদ।
mail-receipt-title = রসিদ #{ $id }
mail-receipt-what = আপনি যা পাঠিয়েছেন
mail-received-at = { $at } তারিখে পাওয়া গেছে।
mail-reset-ignore = আপনি যদি এটি না চেয়ে থাকেন, তাহলে এই বার্তাটি উপেক্ষা করুন: আপনার পাসওয়ার্ড যেমন আছে তেমনই থাকবে।
mail-reset-link-intro = নতুন পাসওয়ার্ড বেছে নিতে এই লিঙ্কটি খুলুন। এটি একবারই কাজ করে এবং { $minutes } মিনিটে এর মেয়াদ শেষ হয়:
mail-reset-subject = { $site }-এর জন্য আপনার পাসওয়ার্ড রিসেট করুন
mail-reset-text = কেউ (আশা করি আপনিই) { $site }-এ আপনার অ্যাকাউন্টের পাসওয়ার্ড রিসেট করতে চেয়েছেন।
mail-review-in-admin = অ্যাডমিনে এটি পর্যালোচনা করুন
mail-review-note = তাঁদের মন্তব্য: { $note }
mail-review-subject = পর্যালোচনার অনুরোধ: { $title }
mail-review-text = { $who } প্রকাশের আগে আপনাকে { $kind } { $title } পর্যালোচনা করতে অনুরোধ করেছেন।
mail-review-title = পর্যালোচনার অনুরোধ
mail-see-in-admin = অ্যাডমিনে এটি দেখুন
mail-sent-by = { $site } থেকে পাঠানো
mail-verify-button = আমার ঠিকানা নিশ্চিত করুন
mail-verify-subject = { $site }-এর জন্য আপনার ইমেল ঠিকানা নিশ্চিত করুন
mail-verify-text = { $site }-এ সাইন ইন করতে এই ইমেল ঠিকানাটি নিশ্চিত করুন।
mail-verify-title = আপনার ইমেল ঠিকানা নিশ্চিত করুন
mail-welcome-confirm = { $site }-এ আপনার অ্যাকাউন্ট তৈরি সম্পূর্ণ করতে অনুগ্রহ করে এই ইমেল ঠিকানাটি নিশ্চিত করুন।
mail-welcome-ignore = আপনি যদি এটি তৈরি না করে থাকেন, তাহলে এই বার্তাটি উপেক্ষা করুন।
mail-welcome-ignore-remove = আপনি যদি এটি তৈরি না করে থাকেন, তাহলে এই বার্তাটি উপেক্ষা করুন অথবা উত্তর দিন, আমরা এটি মুছে দেব।
mail-welcome-ready = { $site }-এ আপনার অ্যাকাউন্ট তৈরি। এই ইমেল ঠিকানা দিয়ে { $url }-এ সাইন ইন করুন।
mail-welcome-ready-html = { $site }-এ আপনার অ্যাকাউন্ট তৈরি।
mail-welcome-reply-remove = আপনি যদি এটি তৈরি না করে থাকেন, তাহলে এই বার্তার উত্তর দিন, আমরা এটি মুছে দেব।
mail-welcome-subject = { $site }-এ স্বাগতম
mail-welcome-title = স্বাগতম
mail-welcome-with-address = এই ইমেল ঠিকানা দিয়ে।

## Admin (the screens used most; the rest falls back to English)

admin-accounts = অ্যাকাউন্ট
admin-action = পদক্ষেপ
admin-actions = পদক্ষেপগুলি
admin-add-a-block = একটি ব্লক যোগ করুন
admin-add-block = ব্লক যোগ করুন
admin-admin = অ্যাডমিন
admin-any = যেকোনো
admin-anyone = যে কেউ
admin-api-tokens = API টোকেন
admin-app-models = অ্যাপ মডেল
admin-apply-to-the-selected-items = নির্বাচিত আইটেমগুলিতে প্রয়োগ করুন
admin-approve-and-publish = অনুমোদন করে প্রকাশ করুন
admin-audit-log = অডিট লগ
admin-cancel = বাতিল করুন
admin-clear-the-filter = ফিল্টার মুছুন
admin-conflict = আপনি এই { $type } সম্পাদনা করার সময় { $who } এটি সংরক্ষণ করেছেন।
admin-conflict-same = আপনার সংস্করণ ও বর্তমান সংস্করণে ফিল্ডের মান একই।
admin-conflict-same-status = আপনার সংস্করণ ও বর্তমান সংস্করণে ফিল্ডের মান একই, তবে অবস্থা আলাদা।
admin-conflict-versions = আপনি সংস্করণ { $expected } থেকে শুরু করেছিলেন; এখন এটি সংস্করণ { $current }। কিছুই ওভাররাইট হয়নি, এবং আপনার পরিবর্তনগুলি নিচের ফর্মে এখনও আছে।
admin-content = বিষয়বস্তু
admin-control-room = কন্ট্রোল রুম
admin-created-by = তৈরি করেছেন
admin-current-version = বর্তমান সংস্করণ
admin-delete = মুছুন
admin-delete-history-kept = এর ইতিহাস রাখা হয়।
admin-delete-page-removed = এর পৃষ্ঠা { $url } সাইট থেকে সরানো হবে।
admin-delete-question = { $type } { $title } (সংস্করণ { $version }, { $status }) মুছবেন?
admin-draft = খসড়া
admin-draft-not-on-site = খসড়া: সাইটে নেই।
admin-draft-not-on-the-site = খসড়া (সাইটে নেই)
admin-draft-send = খসড়া: সাইটে নেই। প্রস্তুত হলে পর্যালোচনার জন্য পাঠান; যাঁর প্রকাশ করার অনুমতি আছে, তিনি এটি দেখবেন।
admin-drafts = খসড়া
admin-edit = সম্পাদনা করুন
admin-export-as-csv = CSV হিসেবে রপ্তানি করুন
admin-field = ফিল্ড
admin-forms = ফর্ম
admin-history = ইতিহাস
admin-import-from-csv = CSV থেকে আমদানি করুন
admin-jobs = কাজ
admin-list-caption =
    { $count ->
        [one] { $count }টি { $type } আইটেম, পৃষ্ঠা { $page }, মোট { $pages }
       *[other] { $count }টি { $type } আইটেম, পৃষ্ঠা { $page }, মোট { $pages }
    }
admin-media = মিডিয়া
admin-move-down = নিচে সরান
admin-move-up = উপরে সরান
admin-new-item = নতুন { $type }
admin-next-page = পরের পৃষ্ঠা
admin-no-blocks-yet = এখনও কোনো ব্লক নেই।
admin-no-items = কোনো আইটেম নেই।
admin-no-items-match = কোনো আইটেম মেলেনি।
admin-none = (কিছু নেই)
admin-not-published = প্রকাশিত নয়
admin-not-saved-because = সংরক্ষণ হয়নি: { $why }।
admin-not-saved-fields = সংরক্ষণ হয়নি: অনুগ্রহ করে নিচে চিহ্নিত ফিল্ডগুলি ঠিক করুন।
admin-notice-approved = অনুমোদিত ও প্রকাশিত।
admin-notice-created = তৈরি হয়েছে।
admin-notice-deleted = মুছে ফেলা হয়েছে।
admin-notice-restored = পুনরুদ্ধার করা হয়েছে। এটিই এখন বর্তমান সংস্করণ।
admin-notice-saved = সংরক্ষিত। প্রকাশিত পৃষ্ঠাগুলি একটু পরে আবার লেখা হবে।
admin-notice-submitted = পর্যালোচনার জন্য পাঠানো হয়েছে। পর্যালোচকদের জানানো হয়েছে।
admin-notice-returned = পরিবর্তনের জন্য ফেরত পাঠানো হয়েছে। লেখককে জানানো হয়েছে।
admin-notice-withdrawn = পর্যালোচনার অনুরোধ প্রত্যাহার করা হয়েছে।
admin-on-the-site = সাইটে
admin-orders = অর্ডার
admin-preview = সাইটের লেআউটে প্রিভিউ
admin-preview-draft = সাইটের লেআউটে খসড়ার প্রিভিউ
admin-previous-page = আগের পৃষ্ঠা
admin-publish = প্রকাশ করুন
admin-published = প্রকাশিত।
admin-publishing = প্রকাশনা
admin-read-only = (শুধু পড়ার জন্য)
admin-read-only-type = আপনার ভূমিকা অনুযায়ী আপনি এই { $type } পড়তে পারেন, কিন্তু পরিবর্তন করতে পারেন না।
admin-redirects = রিডাইরেক্ট
admin-review = পর্যালোচনা
admin-roles = ভূমিকা
admin-save = সংরক্ষণ করুন
admin-save-my-version = আমার সংস্করণ সংরক্ষণ করুন
admin-search-titles = শিরোনাম খুঁজুন
admin-select = নির্বাচন করুন
admin-send-for-review = পর্যালোচনার জন্য পাঠান
admin-sent-by-who = , { $who } পাঠিয়েছেন
admin-separate-terms-with-commas = শব্দগুলি কমা দিয়ে আলাদা করুন।
admin-signed-in-as = { $name } ({ $email }) হিসেবে সাইন ইন করা আছে।
admin-signed-in-roles = { $name } ({ $email }) হিসেবে সাইন ইন করা আছে, ভূমিকা: { $roles }।
admin-slug = স্লাগ
admin-slug-empty = শিরোনাম থেকে তৈরি করতে খালি রাখুন।
admin-slug-help = পৃষ্ঠার ঠিকানার অংশ।
admin-slug-moves = এটি বদলালে পৃষ্ঠার ঠিকানা বদলে যায়।
admin-someone = কেউ
admin-taxonomy = শ্রেণিবিন্যাস
admin-title = শিরোনাম
admin-type = ধরন
admin-unpublish = প্রকাশ বাতিল করুন
admin-updated = হালনাগাদ করা হয়েছে
admin-version = সংস্করণ
admin-version-status = সংস্করণ { $version }, { $status }, হালনাগাদ করা হয়েছে
admin-view-on-the-site = সাইটে দেখুন
admin-view-site = সাইট দেখুন
admin-waiting-for-review = পর্যালোচনার অপেক্ষায়
admin-webhooks = Webhooks
admin-your-changes-were-not-saved = আপনার পরিবর্তনগুলি সংরক্ষণ করা হয়নি
admin-your-roles-cannot-publish-or = (আপনার ভূমিকা প্রকাশ বা প্রকাশ বাতিল করতে পারে না)
admin-your-roles-do-not-show-any-content = আপনার ভূমিকায় কোনো বিষয়বস্তুর ধরন দেখা যায় না।
admin-your-version = আপনার সংস্করণ
items = আইটেম
remove = সরান
status = অবস্থা
status-draft = খসড়া
status-published = প্রকাশিত

## Translation status (/admin/translations/)
admin-translations = অনুবাদ
admin-tr-forbidden = অনুবাদের অবস্থা দেখা: এর জন্য একাধিক ভাষার সাইট এবং অনুবাদযোগ্য কোনো ধরন দেখার অধিকার দরকার
admin-tr-intro = প্রতিটি সংখ্যা সেই ভাষায় সেই অবস্থায় থাকা { $source } আইটেমের সংখ্যা। তালিকা দেখতে একটি বেছে নিন।
admin-tr-by-language = ভাষা অনুযায়ী
admin-tr-list = আইটেম ও তাদের অনুবাদ
admin-tr-language = ভাষা
admin-tr-all-languages = সব ভাষা
admin-tr-type = কনটেন্টের ধরন
admin-tr-state = অবস্থা
admin-tr-all-states = সব অবস্থা
admin-tr-filter = দেখান
admin-tr-open = { $title }-এর অনুবাদ খুলুন
admin-tr-edit-translation = অনুবাদ সম্পাদনা করুন
admin-tr-pages = তালিকার পাতা
admin-tr-newer = নতুন
admin-tr-older = পুরোনো
admin-tr-none = কোনো আইটেম মেলেনি।
admin-tr-state-missing = নেই
admin-tr-state-draft = খসড়া
admin-tr-state-out-of-date = পুরোনো হয়ে গেছে
admin-tr-state-up-to-date = হালনাগাদ

## Second factors and sessions per role

second-factor-title = আর একটি ধাপ: দ্বিতীয় প্রমাণ
second-factor-intro = আপনার ভূমিকার জন্য এটি যে আপনিই, তা প্রমাণের একাধিক উপায় দরকার। এগিয়ে যেতে একটি পাসকি যোগ করুন। আপনি এখনও সাইন ইন করেননি।
second-factor-prove = আপনার ভূমিকার জন্য দ্বিতীয় প্রমাণ দরকার। এগিয়ে যেতে আপনার পাসকি ব্যবহার করুন। আপনি এখনও সাইন ইন করেননি।
second-factor-add-passkey = পাসকি যোগ করুন
second-factor-totp = অথবা আপনার পাসওয়ার্ডের সঙ্গে অথেন্টিকেটর অ্যাপের কোড ব্যবহার করুন
sessions-title = আপনি কোথায় সাইন ইন করে আছেন
sessions-intro = এর কোনোটি চিনতে না পারলে সেটি শেষ করুন এবং আপনার সাইন-ইনের উপায় বদলান।
sessions-this-one = এই ব্রাউজার
sessions-other = অন্য সেশন
sessions-unknown-browser = অজানা ব্রাউজার
sessions-address = ঠিকানা { $ip }
sessions-times = { $from } থেকে, শেষ ব্যবহার { $seen }
sessions-end = এই সেশন শেষ করুন
sessions-end-one = { $from }-এর সেশন শেষ করুন
sessions-end-others = বাকি সব শেষ করুন
sessions-end-all = সব সেশন শেষ করুন
sessions-ended = সেশনটি শেষ হয়েছে।
sessions-others-ended = আপনার বাকি সব সেশন শেষ হয়েছে।
sessions-none = কোথাও সাইন ইন করা নেই।
admin-notice-sessions-ended = সেশনগুলি শেষ হয়েছে।
admin-role-policy = প্রতিটি ভূমিকার সাইন-ইন নিয়ম
admin-role-policy-hint = সাইন ইন করতে প্রতিটি ভূমিকার কী দরকার এবং তার সেশন কতক্ষণ চলে। ভূমিকাহীন অ্যাকাউন্ট সদস্যদের নিয়ম মেনে চলে।
admin-role-policy-for = সাইন-ইন নিয়ম: { $role }
admin-role-policy-passkey = সংরক্ষণ করতে হলে গত কয়েক মিনিটের মধ্যে আপনার পাসকি দিয়ে যাচাই করা থাকতে হবে।
admin-role-policy-confirm = আগে আপনার পাসকি দিয়ে যাচাই করুন
admin-role-policy-privileged = সবসময় পাসকি দরকার।
admin-role-policy-missing = যেসব অ্যাকাউন্টের এখনও দ্বিতীয় প্রমাণ নেই: { $accounts }টির মধ্যে { $missing }টি।
admin-role-policy-second-factor = দ্বিতীয় প্রমাণ আবশ্যক করুন
admin-role-policy-second-factor-hint = পাসকি, অথবা এই সাইট পাসওয়ার্ডের অনুমতি দিলে পাসওয়ার্ডের সঙ্গে অথেন্টিকেটর অ্যাপের কোড। ইমেলে পাঠানো কোড এবং সাইন-ইন প্রদানকারীর নিজস্ব যাচাই গণ্য হয় না। যেসব অ্যাকাউন্টের এটি নেই, তারা পরের অনুরোধে এটি যোগ করে।
admin-role-policy-session = সেশনের সর্বোচ্চ সময়, মিনিটে
admin-role-policy-idle = কার্যকলাপ ছাড়া সর্বোচ্চ সময়, মিনিটে
admin-role-policy-max = একসঙ্গে সর্বোচ্চ সেশন
admin-role-policy-empty-any = সীমা না চাইলে খালি রাখুন। সীমা ছাড়ালে সবচেয়ে পুরোনো সেশন শেষ হয়।
admin-role-policy-empty-host = সার্ভারের নিজস্ব সীমা { $max } রাখতে খালি রাখুন।
admin-role-policy-at-once = কঠোরতর নিয়ম এখন সাইন ইন করে থাকা ব্যক্তিদের ক্ষেত্রেও তাদের পরের অনুরোধে প্রযোজ্য হয়।
admin-role-policy-on = দ্বিতীয় প্রমাণ আবশ্যক।
admin-role-policy-off = দ্বিতীয় প্রমাণ আবশ্যক নয়।
admin-security-policy-saved = নিয়মগুলি সংরক্ষিত হয়েছে। পরিবর্তনটি অডিট লগে আছে।
admin-no-account-with-address = এই ঠিকানার কোনো অ্যাকাউন্ট নেই। সম্পূর্ণ ঠিকানা লিখুন।
