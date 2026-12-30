### हिन्दी में Hammerwright का पाठ।
### MACHINE-DRAFTED FIRST PASS: drafted by a machine and not yet reviewed
### by a fluent speaker. Review it before relying on it (DECISIONS.md,
### "Internationalisation"; docs: "Languages").
### Covers the visitors' pages, account pages, mail, errors and the
### admin's main screens; anything missing is shown in English and listed
### by `engine doctor`. Hindi plural categories: one (0, 1 and fractions
### below 1) and other. Wording uses the polite “आप”.

-brand = Hammerwright

## Site pages

all = सभी
breadcrumb = पेज का रास्ता
browse = ब्राउज़ करें
built-with = इससे बना
chart = चार्ट
clear = साफ़ करें
close = बंद करें
data = डेटा
filter = फ़िल्टर
filter-by = { $vocabulary } के अनुसार फ़िल्टर करें
form-back = वापस
form-choose = चुनें…
form-required = (ज़रूरी)
form-step-done = (पूरा)
form-steps = चरण
gallery = गैलरी
get-started = शुरू करें
home-latest = नवीनतम
label = लेबल
leave-empty = इसे खाली छोड़ें
menu = मेनू
nav-main = मुख्य
next = अगला
not-found-home = होम पेज पर जाएँ
not-found-text = इस पते पर कोई पेज नहीं है। हो सकता है वह कहीं और चला गया हो, या लिंक गलत लिखा गया हो।
not-found-title = पेज नहीं मिला
nothing-to-show = दिखाने के लिए कुछ नहीं है।
nothing-yet = यहाँ अभी कुछ नहीं है।
on-this-page = इस पेज पर
open = खोलें
open-as-page = (पेज के रूप में खोलें)
page-of = पेज { $page }, कुल { $pages }
pagination = पेज
pagination-newer = ← नए
pagination-older = पुराने →
previous = पिछला
previous-and-next = पिछला और अगला
related = संबंधित
search = खोजें
search-more = और परिणाम
search-needs-js = इस साइट पर खोज के लिए JavaScript ज़रूरी है।
search-pages = परिणाम पेज
search-previous = पिछले परिणाम
search-results =
    { $count ->
        [0] “{ $query }” के लिए कोई परिणाम नहीं
        [one] “{ $query }” के लिए { $count } परिणाम
       *[other] “{ $query }” के लिए { $count } परिणाम
    }
search-try-other = दूसरे या कम शब्दों से खोजें।
skip-to-content = सामग्री पर जाएँ
table-none = कोई नहीं
table-range = { $total } में से { $first }–{ $last }
value = मान

## Account pages

account-admin = एडमिन
account-deleted-person = हटाया गया खाता
account-profile = प्रोफ़ाइल
ask-new-link = नया लिंक माँगें
back-to-sign-in = साइन इन पर वापस जाएँ
change-password = पासवर्ड बदलें
change-your-password = अपना पासवर्ड बदलें
check-email = अपना ईमेल देखें
confirm-link-invalid = यह पुष्टि लिंक मान्य नहीं है: इसका पहले ही इस्तेमाल हो चुका है या इसकी समय-सीमा खत्म हो गई है। नया लिंक पाने के लिए साइन इन करें।
continue = जारी रखें
create-account = खाता बनाएँ
create-account-button = खाता बनाएँ
current-password = मौजूदा पासवर्ड
email-address = ईमेल पता
forgot-password = पासवर्ड भूल गए?
form-expired = फ़ॉर्म की समय-सीमा खत्म हो गई
form-expired-text = यह फ़ॉर्म स्वीकार नहीं हुआ: इसमें सुरक्षा टोकन नहीं है, टोकन पुराना हो गया है, या इसे किसी दूसरी साइट से भेजा गया था। वापस जाएँ, पेज को फिर से लोड करें और दोबारा कोशिश करें।
form-not-accepted = यह फ़ॉर्म स्वीकार नहीं हुआ।
have-account = क्या आपका पहले से खाता है?
link-not-valid = लिंक मान्य नहीं है
login-invalid = ईमेल पता या पासवर्ड सही नहीं है।
login-limited = बहुत सारी कोशिशें असफल रहीं। 15 मिनट रुककर फिर कोशिश करें, या अपना पासवर्ड रीसेट करें।
mail-reset-button = नया पासवर्ड चुनें
name = नाम
new-password = नया पासवर्ड
new-password-again = नया पासवर्ड दोबारा
notice-logout = आप साइन आउट हो गए हैं।
notice-name = आपका नाम सहेज लिया गया।
notice-oidc-already = यह साइन-इन पहले से आपके खाते से जुड़ा था।
notice-oidc-last = अलग नहीं किया गया: आपके खाते में पासवर्ड नहीं है, इसलिए साइन इन करने का यही एकमात्र तरीका है। पहले पासवर्ड सेट करें (साइन-इन पेज पर “पासवर्ड भूल गए?” का इस्तेमाल करें)।
notice-oidc-linked = साइन-इन प्रदाता आपके खाते से जुड़ गया है।
notice-oidc-unlinked = साइन-इन प्रदाता अलग कर दिया गया।
notice-password = आपका पासवर्ड बदल दिया गया। दूसरे डिवाइस साइन आउट कर दिए गए।
notice-preferences = आपकी भाषा और समय क्षेत्र सहेज लिए गए।
notice-reset = आपका पासवर्ड बदल दिया गया। नए पासवर्ड से साइन इन करें।
notice-totp-off = दो-चरणीय साइन-इन बंद है।
notice-totp-on = दो-चरणीय साइन-इन चालू है।
notice-verified = आपके ईमेल पते की पुष्टि हो गई। जारी रखने के लिए साइन इन करें।
or-sign-in-with = या इससे साइन इन करें
password = पासवर्ड
password-help-words = कम से कम 12 अक्षर। कुछ आपस में असंबंधित शब्द एक अच्छा पासवर्ड बनाते हैं।
password-length-help = कम से कम 12 अक्षर।
profile-language = भाषा
profile-language-heading = भाषा और समय क्षेत्र
profile-language-help = इन पेजों की और साइट से आपको भेजे जाने वाले ईमेल की भाषा, और वह समय क्षेत्र जिसमें समय दिखाया जाता है।
profile-save-language = भाषा और समय क्षेत्र सहेजें
profile-site-default = साइट का डिफ़ॉल्ट
profile-this = यह
profile-time-zone = समय क्षेत्र
profile-time-zone-help = समय क्षेत्र का नाम, जैसे Asia/Kolkata या America/New_York; साइट का समय क्षेत्र इस्तेमाल करने के लिए खाली छोड़ें।
profile-time-zone-unknown = इस नाम का कोई समय क्षेत्र नहीं है।
register-limited = हाल ही में आपके नेटवर्क से बहुत सारे खाते बनाए गए हैं। बाद में फिर कोशिश करें।
reset-link-invalid = पासवर्ड रीसेट करने का यह लिंक अमान्य है, पहले ही इस्तेमाल हो चुका है, या इसकी समय-सीमा खत्म हो गई है।
reset-sent = अगर इस पते का कोई खाता है, तो नया पासवर्ड चुनने का लिंक भेजा जा रहा है। यह एक बार, एक घंटे तक काम करता है।
reset-your-password = अपना पासवर्ड रीसेट करें
save-name = नाम सहेजें
send-reset-link = रीसेट लिंक भेजें
set-password = पासवर्ड सेट करें
sign-in = साइन इन करें
sign-in-with = { $provider } से साइन इन करें
sign-out = साइन आउट करें
sso-heading = साइन-इन प्रदाता
sso-last = आपके खाते में पासवर्ड नहीं है: कम से कम एक प्रदाता जुड़ा रहने दें, या साइन-इन पेज पर “पासवर्ड भूल गए?” से पासवर्ड सेट करें।
sso-link = { $provider } जोड़ें
sso-linked = जुड़ा है
sso-no-longer-offered = यह साइट अब इसे नहीं देती
sso-not-linked = जुड़ा नहीं है।
sso-text = यहाँ के पासवर्ड के बिना, अपने किसी दूसरे खाते से साइन इन करें।
sso-unlink = { $provider } अलग करें
this-password = यह पासवर्ड
totp-code = ऐप से मिला कोड
totp-code-app = आपके ऑथेंटिकेटर ऐप से मिला कोड
totp-heading = दो-चरणीय साइन-इन
totp-key = कुंजी:
totp-limited = बहुत सारी कोशिशें असफल रहीं। 15 मिनट रुककर फिर से साइन इन करें।
totp-off-text = बंद है। इसे चालू करने के लिए, यह कोड किसी ऑथेंटिकेटर ऐप से स्कैन करें (या कुंजी हाथ से जोड़ें, समय-आधारित), फिर ऐप में दिखा कोड डालें।
totp-on-text = चालू है। साइन इन करते समय आपके ऑथेंटिकेटर ऐप का कोड माँगा जाता है।
totp-password-to-off = इसे बंद करने के लिए आपका पासवर्ड
totp-qr-caption = आपकी दो-चरणीय कुंजी वाला QR कोड
totp-the-code = कोड
totp-turn-off = दो-चरणीय साइन-इन बंद करें
totp-turn-on = दो-चरणीय साइन-इन चालू करें
totp-unavailable = बंद है। इस साइट पर दो-चरणीय साइन-इन अभी उपलब्ध नहीं है।
totp-wrong = यह कोड सही नहीं है। अपने ऐप का मौजूदा कोड इस्तेमाल करें।
your-name = आपका नाम
your-profile = आपकी प्रोफ़ाइल

## Errors

no-such-page = ऐसा कोई पेज नहीं है।
not-found = नहीं मिला
server-error-text = सर्वर यह अनुरोध पूरा नहीं कर सका। थोड़ी देर में फिर कोशिश करें।
something-wrong = कुछ गलत हो गया
unavailable-retry =
    { $unit ->
        [moment] कृपया थोड़ी देर में फिर कोशिश करें।
        [seconds] कृपया लगभग { $n } सेकंड में फिर कोशिश करें।
       *[minutes] कृपया लगभग { $n } मिनट में फिर कोशिश करें।
    }
unavailable-text = { $what } अभी उपलब्ध नहीं है। साइट का बाकी हिस्सा काम कर रहा है।
unavailable-title = अस्थायी रूप से उपलब्ध नहीं
unavailable-what =
    { $compartment ->
        [health] स्वास्थ्य जाँच
        [sign-in] साइन इन
        [forms] यह फ़ॉर्म भेजना
        [payments] दुकान
        [search] खोज
        [realtime] लाइव अपडेट
        [api] API
        [editing] संपादन
        [jobs] बैकग्राउंड काम
        [mail] ईमेल भेजना
        [webhooks] Webhooks
        [sharing] फ़ीड और सोशल कार्ड
       *[other] यह पेज
    }

## Mail

mail-copy-link = या यह पता अपने ब्राउज़र में कॉपी करें: { $link }
mail-decision-approved-text = { $who } ने { $kind } { $title } को स्वीकृत करके प्रकाशित कर दिया।
mail-decision-back-text = { $who } ने { $kind } { $title } को बदलावों के लिए वापस भेजा।
mail-decision-changes = बदलावों का अनुरोध
mail-decision-note = टिप्पणी: { $note }
mail-decision-published = प्रकाशित
mail-hello = नमस्ते,
mail-hello-name = नमस्ते { $name },
mail-ignore = अगर आपने यह नहीं माँगा था, तो इस संदेश को अनदेखा करें।
mail-link-once = यह लिंक एक बार काम करता है और { $minutes } मिनट में समाप्त हो जाता है।
mail-link-once-hours = यह लिंक एक बार काम करता है और { $hours } घंटे में समाप्त हो जाता है
mail-notify-subject = नया { $form } #{ $id }
mail-notify-text = { $site } पर { $at } को एक नया { $form } आया (#{ $id })।
mail-open-in-admin = इसे एडमिन में खोलें
mail-preview = पूर्वावलोकन
mail-receipt-keep = यह संदेश अपने रिकॉर्ड के लिए रखें।
mail-receipt-reference = संदर्भ: #{ $id }
mail-receipt-subject = हमें आपका { $form } मिल गया (#{ $id })
mail-receipt-text = धन्यवाद। यह उस { $form } की रसीद है जो आपने { $at } को { $site } पर भेजा था।
mail-receipt-title = रसीद #{ $id }
mail-receipt-what = आपने क्या भेजा
mail-received-at = { $at } को मिला।
mail-reset-ignore = अगर आपने यह नहीं माँगा था, तो इस संदेश को अनदेखा करें: आपका पासवर्ड जैसा है वैसा ही रहेगा।
mail-reset-link-intro = नया पासवर्ड चुनने के लिए यह लिंक खोलें। यह एक बार काम करता है और { $minutes } मिनट में समाप्त हो जाता है:
mail-reset-subject = { $site } के लिए अपना पासवर्ड रीसेट करें
mail-reset-text = किसी ने (उम्मीद है आपने) { $site } पर आपके खाते का पासवर्ड रीसेट करने का अनुरोध किया है।
mail-review-in-admin = एडमिन में इसकी समीक्षा करें
mail-review-note = उनकी टिप्पणी: { $note }
mail-review-subject = समीक्षा का अनुरोध: { $title }
mail-review-text = { $who } चाहते हैं कि प्रकाशित होने से पहले आप { $kind } { $title } की समीक्षा करें।
mail-review-title = समीक्षा का अनुरोध
mail-see-in-admin = इसे एडमिन में देखें
mail-sent-by = { $site } द्वारा भेजा गया
mail-verify-button = मेरे पते की पुष्टि करें
mail-verify-subject = { $site } के लिए अपने ईमेल पते की पुष्टि करें
mail-verify-text = { $site } में साइन इन करने के लिए इस ईमेल पते की पुष्टि करें।
mail-verify-title = अपने ईमेल पते की पुष्टि करें
mail-welcome-confirm = { $site } पर अपना खाता बनाना पूरा करने के लिए कृपया इस ईमेल पते की पुष्टि करें।
mail-welcome-ignore = अगर आपने इसे नहीं बनाया, तो इस संदेश को अनदेखा करें।
mail-welcome-ignore-remove = अगर आपने इसे नहीं बनाया, तो इस संदेश को अनदेखा करें या जवाब दें, हम इसे हटा देंगे।
mail-welcome-ready = { $site } पर आपका खाता तैयार है। इस ईमेल पते से { $url } पर साइन इन करें।
mail-welcome-ready-html = { $site } पर आपका खाता तैयार है।
mail-welcome-reply-remove = अगर आपने इसे नहीं बनाया, तो इस संदेश का जवाब दें, हम इसे हटा देंगे।
mail-welcome-subject = { $site } में आपका स्वागत है
mail-welcome-title = स्वागत है
mail-welcome-with-address = इस ईमेल पते के साथ।

## Admin (the screens used most; the rest falls back to English)

admin-accounts = खाते
admin-action = कार्रवाई
admin-actions = कार्रवाइयाँ
admin-add-a-block = एक ब्लॉक जोड़ें
admin-add-block = ब्लॉक जोड़ें
admin-admin = एडमिन
admin-any = कोई भी
admin-anyone = कोई भी व्यक्ति
admin-api-tokens = API टोकन
admin-app-models = ऐप मॉडल
admin-apply-to-the-selected-items = चुने गए आइटम पर लागू करें
admin-approve-and-publish = स्वीकृत करें और प्रकाशित करें
admin-audit-log = ऑडिट लॉग
admin-cancel = रद्द करें
admin-clear-the-filter = फ़िल्टर हटाएँ
admin-conflict = जब आप यह { $type } संपादित कर रहे थे, तब { $who } ने इसे सहेज दिया।
admin-conflict-same = आपके संस्करण और मौजूदा संस्करण में फ़ील्ड के मान एक जैसे हैं।
admin-conflict-same-status = आपके संस्करण और मौजूदा संस्करण में फ़ील्ड के मान एक जैसे हैं, लेकिन स्थिति अलग है।
admin-conflict-versions = आपने संस्करण { $expected } से शुरू किया था; अब यह संस्करण { $current } है। कुछ भी अधिलेखित नहीं हुआ, और आपके बदलाव नीचे फ़ॉर्म में अब भी मौजूद हैं।
admin-content = सामग्री
admin-control-room = कंट्रोल रूम
admin-created-by = बनाने वाले
admin-current-version = मौजूदा संस्करण
admin-delete = हटाएँ
admin-delete-history-kept = इसका इतिहास रखा जाता है।
admin-delete-page-removed = इसका पेज { $url } साइट से हटा दिया जाएगा।
admin-delete-question = { $type } { $title } (संस्करण { $version }, { $status }) हटाएँ?
admin-draft = ड्राफ़्ट
admin-draft-not-on-site = ड्राफ़्ट: साइट पर नहीं है।
admin-draft-not-on-the-site = ड्राफ़्ट (साइट पर नहीं है)
admin-draft-send = ड्राफ़्ट: साइट पर नहीं है। तैयार होने पर इसे समीक्षा के लिए भेजें; जिसे प्रकाशित करने की अनुमति है, वह इसे देखेगा।
admin-drafts = ड्राफ़्ट
admin-edit = संपादित करें
admin-export-as-csv = CSV के रूप में निर्यात करें
admin-field = फ़ील्ड
admin-forms = फ़ॉर्म
admin-history = इतिहास
admin-import-from-csv = CSV से आयात करें
admin-jobs = जॉब
admin-list-caption =
    { $count ->
        [one] { $count } { $type } आइटम, पेज { $page }, कुल { $pages }
       *[other] { $count } { $type } आइटम, पेज { $page }, कुल { $pages }
    }
admin-media = मीडिया
admin-move-down = नीचे ले जाएँ
admin-move-up = ऊपर ले जाएँ
admin-new-item = नया { $type }
admin-next-page = अगला पेज
admin-no-blocks-yet = अभी कोई ब्लॉक नहीं है।
admin-no-items = कोई आइटम नहीं।
admin-no-items-match = कोई आइटम मेल नहीं खाता।
admin-none = (कोई नहीं)
admin-not-published = प्रकाशित नहीं
admin-not-saved-because = सहेजा नहीं गया: { $why }।
admin-not-saved-fields = सहेजा नहीं गया: कृपया नीचे चिह्नित फ़ील्ड ठीक करें।
admin-notice-approved = स्वीकृत और प्रकाशित।
admin-notice-created = बनाया गया।
admin-notice-deleted = हटाया गया।
admin-notice-restored = पुनर्स्थापित किया गया। अब यही मौजूदा संस्करण है।
admin-notice-saved = सहेजा गया। प्रकाशित पेज थोड़ी देर में फिर से लिखे जाएँगे।
admin-notice-submitted = समीक्षा के लिए भेजा गया। समीक्षकों को सूचित कर दिया गया।
admin-notice-returned = बदलावों के लिए वापस भेजा गया। लेखक को सूचित कर दिया गया।
admin-notice-withdrawn = समीक्षा का अनुरोध वापस लिया गया।
admin-on-the-site = साइट पर
admin-orders = ऑर्डर
admin-preview = साइट के लेआउट में पूर्वावलोकन
admin-preview-draft = ड्राफ़्ट का साइट के लेआउट में पूर्वावलोकन
admin-previous-page = पिछला पेज
admin-publish = प्रकाशित करें
admin-published = प्रकाशित।
admin-publishing = प्रकाशन
admin-read-only = (केवल पढ़ने के लिए)
admin-read-only-type = आपकी भूमिकाएँ आपको यह { $type } पढ़ने देती हैं, बदलने नहीं।
admin-redirects = रीडायरेक्ट
admin-review = समीक्षा
admin-roles = भूमिकाएँ
admin-save = सहेजें
admin-save-my-version = मेरा संस्करण सहेजें
admin-search-titles = शीर्षक खोजें
admin-select = चुनें
admin-send-for-review = समीक्षा के लिए भेजें
admin-sent-by-who = , { $who } द्वारा भेजा गया
admin-separate-terms-with-commas = शब्दों को अल्पविराम से अलग करें।
admin-signed-in-as = { $name } ({ $email }) के रूप में साइन इन हैं।
admin-signed-in-roles = { $name } ({ $email }) के रूप में साइन इन हैं, भूमिकाएँ: { $roles }।
admin-slug = स्लग
admin-slug-empty = शीर्षक से बनाने के लिए खाली छोड़ें।
admin-slug-help = पेज के पते का हिस्सा।
admin-slug-moves = इसे बदलने से पेज का पता बदल जाता है।
admin-someone = कोई
admin-taxonomy = वर्गीकरण
admin-title = शीर्षक
admin-type = प्रकार
admin-unpublish = प्रकाशन हटाएँ
admin-updated = अपडेट किया गया
admin-version = संस्करण
admin-version-status = संस्करण { $version }, { $status }, अपडेट किया गया
admin-view-on-the-site = साइट पर देखें
admin-view-site = साइट देखें
admin-waiting-for-review = समीक्षा की प्रतीक्षा में
admin-webhooks = Webhooks
admin-your-changes-were-not-saved = आपके बदलाव सहेजे नहीं गए
admin-your-roles-cannot-publish-or = (आपकी भूमिकाएँ प्रकाशित या अप्रकाशित नहीं कर सकतीं)
admin-your-roles-do-not-show-any-content = आपकी भूमिकाओं में कोई सामग्री प्रकार नहीं दिखता।
admin-your-version = आपका संस्करण
items = आइटम
remove = हटाएँ
status = स्थिति
status-draft = ड्राफ़्ट
status-published = प्रकाशित

## Translation status (/admin/translations/)
admin-translations = अनुवाद
admin-tr-forbidden = अनुवाद की स्थिति देखना: इसके लिए एक से अधिक भाषाओं वाली साइट और किसी अनुवाद-योग्य प्रकार को देखने का अधिकार चाहिए
admin-tr-intro = हर संख्या उस भाषा में उस स्थिति वाले { $source } आइटम की गिनती है। सूची देखने के लिए एक चुनें।
admin-tr-by-language = भाषा के अनुसार
admin-tr-list = आइटम और उनके अनुवाद
admin-tr-language = भाषा
admin-tr-all-languages = सभी भाषाएँ
admin-tr-type = सामग्री का प्रकार
admin-tr-state = स्थिति
admin-tr-all-states = सभी स्थितियाँ
admin-tr-filter = दिखाएँ
admin-tr-open = { $title } के अनुवाद खोलें
admin-tr-edit-translation = अनुवाद संपादित करें
admin-tr-pages = सूची के पृष्ठ
admin-tr-newer = नए
admin-tr-older = पुराने
admin-tr-none = कोई आइटम मेल नहीं खाता।
admin-tr-state-missing = अनुपलब्ध
admin-tr-state-draft = ड्राफ़्ट
admin-tr-state-out-of-date = पुराना
admin-tr-state-up-to-date = अद्यतन

## Second factors and sessions per role

second-factor-title = एक और चरण: दूसरा प्रमाण
second-factor-intro = आपकी भूमिका के लिए यह साबित करने के एक से ज़्यादा तरीके चाहिए कि यह आप ही हैं। आगे बढ़ने के लिए पासकी जोड़ें। आपने अभी साइन इन नहीं किया है।
second-factor-prove = आपकी भूमिका के लिए दूसरा प्रमाण चाहिए। आगे बढ़ने के लिए अपनी पासकी इस्तेमाल करें। आपने अभी साइन इन नहीं किया है।
second-factor-add-passkey = पासकी जोड़ें
second-factor-totp = या अपने पासवर्ड के साथ ऑथेंटिकेटर ऐप का कोड इस्तेमाल करें
sessions-title = आप कहाँ साइन इन हैं
sessions-intro = अगर आप इनमें से किसी को नहीं पहचानते, तो उसे खत्म करें और साइन इन का तरीका बदलें।
sessions-this-one = यह ब्राउज़र
sessions-other = दूसरा सत्र
sessions-unknown-browser = अज्ञात ब्राउज़र
sessions-address = पता { $ip }
sessions-times = { $from } से, आखिरी बार { $seen } को इस्तेमाल हुआ
sessions-end = यह सत्र खत्म करें
sessions-end-one = { $from } का सत्र खत्म करें
sessions-end-others = बाकी सभी खत्म करें
sessions-end-all = सभी सत्र खत्म करें
sessions-ended = सत्र खत्म हो गया है।
sessions-others-ended = आपके बाकी सभी सत्र खत्म हो गए हैं।
sessions-none = कहीं भी साइन इन नहीं है।
admin-notice-sessions-ended = सत्र खत्म हो गए हैं।
admin-role-policy = हर भूमिका के साइन-इन नियम
admin-role-policy-hint = हर भूमिका को साइन इन के लिए क्या चाहिए और उसके सत्र कितने समय चलते हैं। बिना भूमिका वाले खाते पर सदस्यों के नियम लागू होते हैं।
admin-role-policy-for = साइन-इन नियम: { $role }
admin-role-policy-passkey = सहेजने के लिए ज़रूरी है कि आपने पिछले कुछ मिनटों में अपनी पासकी से जाँच की हो।
admin-role-policy-confirm = पहले अपनी पासकी से जाँच करें
admin-role-policy-privileged = हमेशा पासकी चाहिए।
admin-role-policy-missing = जिन खातों के पास अभी दूसरा प्रमाण नहीं है: { $accounts } में से { $missing }।
admin-role-policy-second-factor = दूसरा प्रमाण ज़रूरी करें
admin-role-policy-second-factor-hint = पासकी, या अगर यह साइट पासवर्ड की अनुमति देती है तो पासवर्ड के साथ ऑथेंटिकेटर ऐप का कोड। ईमेल से भेजे गए कोड और साइन-इन प्रदाता की अपनी जाँच नहीं गिनी जाती। जिन खातों के पास यह नहीं है, वे अपने अगले अनुरोध पर इसे जोड़ते हैं।
admin-role-policy-session = सत्र की सबसे लंबी अवधि, मिनटों में
admin-role-policy-idle = बिना गतिविधि के सबसे लंबा समय, मिनटों में
admin-role-policy-max = एक साथ ज़्यादा से ज़्यादा सत्र
admin-role-policy-empty-any = कोई सीमा न रखने के लिए खाली छोड़ें। सीमा पार होने पर सबसे पुराना सत्र खत्म होता है।
admin-role-policy-empty-host = सर्वर की अपनी सीमा { $max } के लिए खाली छोड़ें।
admin-role-policy-at-once = सख्त नियम अभी साइन इन लोगों पर भी, उनके अगले अनुरोध पर, लागू होता है।
admin-role-policy-on = दूसरा प्रमाण ज़रूरी है।
admin-role-policy-off = दूसरा प्रमाण ज़रूरी नहीं है।
admin-security-policy-saved = नियम सहेज लिए गए हैं। यह बदलाव ऑडिट लॉग में है।
admin-no-account-with-address = इस पते वाला कोई खाता नहीं है। पूरा पता लिखें।
