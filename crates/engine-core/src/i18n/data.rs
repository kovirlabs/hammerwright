//! Locale data for dates, numbers and currency: a small table per language,
//! taken from CLDR (Unicode CLDR, <https://cldr.unicode.org>, Unicode
//! License v3; see `locales/CLDR-LICENSE.txt`), only the fields the formatting
//! filters use. About 10 KB of static data for the languages below; a
//! language without an entry formats with English data and `engine
//! doctor` says so (DECISIONS.md, "Internationalisation").
//!
//! Date patterns use CLDR's letters: `d dd M MM MMM MMMM y yy EEE EEEE H HH
//! h hh mm ss a z`, text in single quotes.

/// One language's formatting data.
#[derive(Debug)]
pub struct LocaleData {
    /// The language (or language-region) tag this entry is for.
    pub tag: &'static str,
    /// The language's own name for itself (for language switchers).
    pub name: &'static str,
    pub rtl: bool,
    /// Month names as used in dates (CLDR's format context: Polish uses the
    /// genitive, "30 listopada 2026").
    pub months: [&'static str; 12],
    pub months_abbr: [&'static str; 12],
    /// Monday first.
    pub weekdays: [&'static str; 7],
    pub weekdays_abbr: [&'static str; 7],
    pub am_pm: [&'static str; 2],
    /// Date patterns: full, long, medium, short.
    pub date: [&'static str; 4],
    /// Time patterns: with seconds, without.
    pub time: [&'static str; 2],
    /// A date and a time together: `{1}` the date, `{0}` the time.
    pub datetime: &'static str,
    pub decimal: &'static str,
    pub group: &'static str,
    /// CLDR's minimum grouping digits: 2 writes 1234 without a separator.
    pub min_grouping: u8,
    /// Digits per group after the first group of three: 3 (`1,234,567`),
    /// or 2 for the Indian lakh/crore grouping (`12,34,567`).
    pub group2: u8,
    /// Where the currency symbol goes: `¤#`, `¤ #`, `# ¤`.
    pub currency: &'static str,
    /// `#%` or `# %`.
    pub percent: &'static str,
    /// Native digits, when the language does not use 0-9 by default.
    pub digits: Option<[char; 10]>,
}

const NBSP: &str = "\u{a0}";
const NNBSP: &str = "\u{202f}";

const EN_MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const EN_MONTHS_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const EN_DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const EN_DAYS_ABBR: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// English (United States): also the fallback for languages without data.
pub static EN: LocaleData = LocaleData {
    tag: "en",
    name: "English",
    rtl: false,
    months: EN_MONTHS,
    months_abbr: EN_MONTHS_ABBR,
    weekdays: EN_DAYS,
    weekdays_abbr: EN_DAYS_ABBR,
    am_pm: ["AM", "PM"],
    date: ["EEEE, MMMM d, y", "MMMM d, y", "MMM d, y", "M/d/yy"],
    time: ["h:mm:ss a", "h:mm a"],
    datetime: "{1}, {0}",
    decimal: ".",
    group: ",",
    min_grouping: 1,
    group2: 3,
    currency: "¤#",
    percent: "#%",
    digits: None,
};

static EN_GB: LocaleData = LocaleData {
    tag: "en-GB",
    name: "English (UK)",
    am_pm: ["am", "pm"],
    date: ["EEEE d MMMM y", "d MMMM y", "d MMM y", "dd/MM/y"],
    time: ["HH:mm:ss", "HH:mm"],
    ..EN
};

static BN: LocaleData = LocaleData {
    tag: "bn",
    name: "বাংলা",
    rtl: false,
    months: [
        "জানুয়ারী",
        "ফেব্রুয়ারী",
        "মার্চ",
        "এপ্রিল",
        "মে",
        "জুন",
        "জুলাই",
        "আগস্ট",
        "সেপ্টেম্বর",
        "অক্টোবর",
        "নভেম্বর",
        "ডিসেম্বর",
    ],
    months_abbr: [
        "জানু",
        "ফেব",
        "মার্চ",
        "এপ্রিল",
        "মে",
        "জুন",
        "জুলাই",
        "আগস্ট",
        "সেপ্টেম্বর",
        "অক্টোবর",
        "নভেম্বর",
        "ডিসেম্বর",
    ],
    weekdays: [
        "সোমবার",
        "মঙ্গলবার",
        "বুধবার",
        "বৃহস্পতিবার",
        "শুক্রবার",
        "শনিবার",
        "রবিবার",
    ],
    weekdays_abbr: [
        "সোম",
        "মঙ্গল",
        "বুধ",
        "বৃহস্পতি",
        "শুক্র",
        "শনি",
        "রবি",
    ],
    am_pm: ["AM", "PM"],
    date: ["EEEE, d MMMM, y", "d MMMM, y", "d MMM, y", "d/M/yy"],
    time: ["h:mm:ss a", "h:mm a"],
    datetime: "{1} {0}",
    decimal: ".",
    group: ",",
    min_grouping: 1,
    group2: 2,
    currency: "#¤",
    percent: "#%",
    // CLDR's default numbering system for Bengali is `beng`.
    digits: Some(['০', '১', '২', '৩', '৪', '৫', '৬', '৭', '৮', '৯']),
};

static DE: LocaleData = LocaleData {
    tag: "de",
    name: "Deutsch",
    rtl: false,
    months: [
        "Januar",
        "Februar",
        "März",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ],
    months_abbr: [
        "Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.", "Nov.",
        "Dez.",
    ],
    weekdays: [
        "Montag",
        "Dienstag",
        "Mittwoch",
        "Donnerstag",
        "Freitag",
        "Samstag",
        "Sonntag",
    ],
    weekdays_abbr: ["Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa.", "So."],
    am_pm: ["AM", "PM"],
    date: ["EEEE, d. MMMM y", "d. MMMM y", "dd.MM.y", "dd.MM.yy"],
    time: ["HH:mm:ss", "HH:mm"],
    datetime: "{1}, {0}",
    decimal: ",",
    group: ".",
    min_grouping: 1,
    group2: 3,
    currency: "# ¤",
    percent: "# %",
    digits: None,
};

static FR: LocaleData = LocaleData {
    tag: "fr",
    name: "Français",
    rtl: false,
    months: [
        "janvier",
        "février",
        "mars",
        "avril",
        "mai",
        "juin",
        "juillet",
        "août",
        "septembre",
        "octobre",
        "novembre",
        "décembre",
    ],
    months_abbr: [
        "janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.",
        "déc.",
    ],
    weekdays: [
        "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi", "dimanche",
    ],
    weekdays_abbr: ["lun.", "mar.", "mer.", "jeu.", "ven.", "sam.", "dim."],
    am_pm: ["AM", "PM"],
    date: ["EEEE d MMMM y", "d MMMM y", "d MMM y", "dd/MM/y"],
    time: ["HH:mm:ss", "HH:mm"],
    datetime: "{1} {0}",
    decimal: ",",
    group: NNBSP,
    min_grouping: 1,
    group2: 3,
    currency: "# ¤",
    percent: "# %",
    digits: None,
};

static ES: LocaleData = LocaleData {
    tag: "es",
    name: "Español",
    rtl: false,
    months: [
        "enero",
        "febrero",
        "marzo",
        "abril",
        "mayo",
        "junio",
        "julio",
        "agosto",
        "septiembre",
        "octubre",
        "noviembre",
        "diciembre",
    ],
    months_abbr: [
        "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
    ],
    weekdays: [
        "lunes",
        "martes",
        "miércoles",
        "jueves",
        "viernes",
        "sábado",
        "domingo",
    ],
    weekdays_abbr: ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"],
    am_pm: ["a.\u{a0}m.", "p.\u{a0}m."],
    date: [
        "EEEE, d 'de' MMMM 'de' y",
        "d 'de' MMMM 'de' y",
        "d MMM y",
        "d/M/yy",
    ],
    time: ["H:mm:ss", "H:mm"],
    datetime: "{1}, {0}",
    decimal: ",",
    group: ".",
    min_grouping: 2,
    group2: 3,
    currency: "# ¤",
    percent: "# %",
    digits: None,
};

static HI: LocaleData = LocaleData {
    tag: "hi",
    name: "हिन्दी",
    rtl: false,
    months: [
        "जनवरी",
        "फ़रवरी",
        "मार्च",
        "अप्रैल",
        "मई",
        "जून",
        "जुलाई",
        "अगस्त",
        "सितंबर",
        "अक्तूबर",
        "नवंबर",
        "दिसंबर",
    ],
    months_abbr: [
        "जन॰",
        "फ़र॰",
        "मार्च",
        "अप्रैल",
        "मई",
        "जून",
        "जुल॰",
        "अग॰",
        "सित॰",
        "अक्तू॰",
        "नव॰",
        "दिस॰",
    ],
    weekdays: [
        "सोमवार",
        "मंगलवार",
        "बुधवार",
        "गुरुवार",
        "शुक्रवार",
        "शनिवार",
        "रविवार",
    ],
    weekdays_abbr: ["सोम", "मंगल", "बुध", "गुरु", "शुक्र", "शनि", "रवि"],
    am_pm: ["am", "pm"],
    date: ["EEEE, d MMMM y", "d MMMM y", "d MMM y", "d/M/yy"],
    time: ["h:mm:ss a", "h:mm a"],
    datetime: "{1}, {0}",
    decimal: ".",
    group: ",",
    min_grouping: 1,
    group2: 2,
    currency: "¤#",
    percent: "#%",
    // CLDR's default numbering system for Hindi is `latn` (0-9); `deva`
    // digits are the native alternative, not the default.
    digits: None,
};

static IT: LocaleData = LocaleData {
    tag: "it",
    name: "Italiano",
    rtl: false,
    months: [
        "gennaio",
        "febbraio",
        "marzo",
        "aprile",
        "maggio",
        "giugno",
        "luglio",
        "agosto",
        "settembre",
        "ottobre",
        "novembre",
        "dicembre",
    ],
    months_abbr: [
        "gen", "feb", "mar", "apr", "mag", "giu", "lug", "ago", "set", "ott", "nov", "dic",
    ],
    weekdays: [
        "lunedì",
        "martedì",
        "mercoledì",
        "giovedì",
        "venerdì",
        "sabato",
        "domenica",
    ],
    weekdays_abbr: ["lun", "mar", "mer", "gio", "ven", "sab", "dom"],
    am_pm: ["AM", "PM"],
    date: ["EEEE d MMMM y", "d MMMM y", "d MMM y", "dd/MM/yy"],
    time: ["HH:mm:ss", "HH:mm"],
    datetime: "{1}, {0}",
    decimal: ",",
    group: ".",
    min_grouping: 1,
    group2: 3,
    currency: "# ¤",
    percent: "#%",
    digits: None,
};

static NL: LocaleData = LocaleData {
    tag: "nl",
    name: "Nederlands",
    rtl: false,
    months: [
        "januari",
        "februari",
        "maart",
        "april",
        "mei",
        "juni",
        "juli",
        "augustus",
        "september",
        "oktober",
        "november",
        "december",
    ],
    months_abbr: [
        "jan", "feb", "mrt", "apr", "mei", "jun", "jul", "aug", "sep", "okt", "nov", "dec",
    ],
    weekdays: [
        "maandag",
        "dinsdag",
        "woensdag",
        "donderdag",
        "vrijdag",
        "zaterdag",
        "zondag",
    ],
    weekdays_abbr: ["ma", "di", "wo", "do", "vr", "za", "zo"],
    am_pm: ["a.m.", "p.m."],
    date: ["EEEE d MMMM y", "d MMMM y", "d MMM y", "dd-MM-y"],
    time: ["HH:mm:ss", "HH:mm"],
    datetime: "{1}, {0}",
    decimal: ",",
    group: ".",
    min_grouping: 1,
    group2: 3,
    currency: "¤ #",
    percent: "#%",
    digits: None,
};

static PT: LocaleData = LocaleData {
    tag: "pt",
    name: "Português",
    rtl: false,
    months: [
        "janeiro",
        "fevereiro",
        "março",
        "abril",
        "maio",
        "junho",
        "julho",
        "agosto",
        "setembro",
        "outubro",
        "novembro",
        "dezembro",
    ],
    months_abbr: [
        "jan.", "fev.", "mar.", "abr.", "mai.", "jun.", "jul.", "ago.", "set.", "out.", "nov.",
        "dez.",
    ],
    weekdays: [
        "segunda-feira",
        "terça-feira",
        "quarta-feira",
        "quinta-feira",
        "sexta-feira",
        "sábado",
        "domingo",
    ],
    weekdays_abbr: ["seg.", "ter.", "qua.", "qui.", "sex.", "sáb.", "dom."],
    am_pm: ["AM", "PM"],
    date: [
        "EEEE, d 'de' MMMM 'de' y",
        "d 'de' MMMM 'de' y",
        "d 'de' MMM 'de' y",
        "dd/MM/y",
    ],
    time: ["HH:mm:ss", "HH:mm"],
    datetime: "{1} {0}",
    decimal: ",",
    group: ".",
    min_grouping: 1,
    group2: 3,
    currency: "¤ #",
    percent: "#%",
    digits: None,
};

static PL: LocaleData = LocaleData {
    tag: "pl",
    name: "Polski",
    rtl: false,
    months: [
        "stycznia",
        "lutego",
        "marca",
        "kwietnia",
        "maja",
        "czerwca",
        "lipca",
        "sierpnia",
        "września",
        "października",
        "listopada",
        "grudnia",
    ],
    months_abbr: [
        "sty", "lut", "mar", "kwi", "maj", "cze", "lip", "sie", "wrz", "paź", "lis", "gru",
    ],
    weekdays: [
        "poniedziałek",
        "wtorek",
        "środa",
        "czwartek",
        "piątek",
        "sobota",
        "niedziela",
    ],
    weekdays_abbr: ["pon.", "wt.", "śr.", "czw.", "pt.", "sob.", "niedz."],
    am_pm: ["AM", "PM"],
    date: ["EEEE, d MMMM y", "d MMMM y", "d MMM y", "d.MM.y"],
    time: ["HH:mm:ss", "HH:mm"],
    datetime: "{1}, {0}",
    decimal: ",",
    group: NBSP,
    min_grouping: 2,
    group2: 3,
    currency: "# ¤",
    percent: "#%",
    digits: None,
};

static AR: LocaleData = LocaleData {
    tag: "ar",
    name: "العربية",
    rtl: true,
    months: [
        "يناير",
        "فبراير",
        "مارس",
        "أبريل",
        "مايو",
        "يونيو",
        "يوليو",
        "أغسطس",
        "سبتمبر",
        "أكتوبر",
        "نوفمبر",
        "ديسمبر",
    ],
    months_abbr: [
        "يناير",
        "فبراير",
        "مارس",
        "أبريل",
        "مايو",
        "يونيو",
        "يوليو",
        "أغسطس",
        "سبتمبر",
        "أكتوبر",
        "نوفمبر",
        "ديسمبر",
    ],
    weekdays: [
        "الاثنين",
        "الثلاثاء",
        "الأربعاء",
        "الخميس",
        "الجمعة",
        "السبت",
        "الأحد",
    ],
    weekdays_abbr: [
        "الاثنين",
        "الثلاثاء",
        "الأربعاء",
        "الخميس",
        "الجمعة",
        "السبت",
        "الأحد",
    ],
    am_pm: ["ص", "م"],
    date: [
        "EEEE، d MMMM y",
        "d MMMM y",
        "dd\u{200f}/MM\u{200f}/y",
        "d\u{200f}/M\u{200f}/y",
    ],
    time: ["h:mm:ss a", "h:mm a"],
    datetime: "{1}، {0}",
    decimal: "٫",
    group: "٬",
    min_grouping: 1,
    group2: 3,
    currency: "# ¤",
    percent: "#٪",
    digits: Some(['٠', '١', '٢', '٣', '٤', '٥', '٦', '٧', '٨', '٩']),
};

static HE: LocaleData = LocaleData {
    tag: "he",
    name: "עברית",
    rtl: true,
    months: [
        "בינואר",
        "בפברואר",
        "במרץ",
        "באפריל",
        "במאי",
        "ביוני",
        "ביולי",
        "באוגוסט",
        "בספטמבר",
        "באוקטובר",
        "בנובמבר",
        "בדצמבר",
    ],
    months_abbr: [
        "בינו׳",
        "בפבר׳",
        "במרץ",
        "באפר׳",
        "במאי",
        "ביוני",
        "ביולי",
        "באוג׳",
        "בספט׳",
        "באוק׳",
        "בנוב׳",
        "בדצמ׳",
    ],
    weekdays: [
        "יום שני",
        "יום שלישי",
        "יום רביעי",
        "יום חמישי",
        "יום שישי",
        "יום שבת",
        "יום ראשון",
    ],
    weekdays_abbr: [
        "יום ב׳",
        "יום ג׳",
        "יום ד׳",
        "יום ה׳",
        "יום ו׳",
        "שבת",
        "יום א׳",
    ],
    am_pm: ["לפנה״צ", "אחה״צ"],
    date: ["EEEE, d MMMM y", "d MMMM y", "d MMM y", "d.M.y"],
    time: ["H:mm:ss", "H:mm"],
    datetime: "{1}, {0}",
    decimal: ".",
    group: ",",
    min_grouping: 1,
    group2: 3,
    currency: "# ¤",
    percent: "#%",
    digits: None,
};

static SW: LocaleData = LocaleData {
    tag: "sw",
    name: "Kiswahili",
    rtl: false,
    months: [
        "Januari",
        "Februari",
        "Machi",
        "Aprili",
        "Mei",
        "Juni",
        "Julai",
        "Agosti",
        "Septemba",
        "Oktoba",
        "Novemba",
        "Desemba",
    ],
    months_abbr: [
        "Jan", "Feb", "Mac", "Apr", "Mei", "Jun", "Jul", "Ago", "Sep", "Okt", "Nov", "Des",
    ],
    weekdays: [
        "Jumatatu",
        "Jumanne",
        "Jumatano",
        "Alhamisi",
        "Ijumaa",
        "Jumamosi",
        "Jumapili",
    ],
    weekdays_abbr: [
        "Jumatatu",
        "Jumanne",
        "Jumatano",
        "Alhamisi",
        "Ijumaa",
        "Jumamosi",
        "Jumapili",
    ],
    am_pm: ["AM", "PM"],
    date: ["EEEE, d MMMM y", "d MMMM y", "d MMM y", "dd/MM/y"],
    time: ["HH:mm:ss", "HH:mm"],
    datetime: "{1} {0}",
    decimal: ".",
    group: ",",
    min_grouping: 1,
    group2: 3,
    currency: "¤ #",
    percent: "#%",
    digits: None,
};

static ZH: LocaleData = LocaleData {
    tag: "zh",
    name: "中文",
    rtl: false,
    months: [
        "1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月",
    ],
    months_abbr: [
        "1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月",
    ],
    weekdays: [
        "星期一",
        "星期二",
        "星期三",
        "星期四",
        "星期五",
        "星期六",
        "星期日",
    ],
    weekdays_abbr: ["周一", "周二", "周三", "周四", "周五", "周六", "周日"],
    am_pm: ["上午", "下午"],
    date: ["y年M月d日EEEE", "y年M月d日", "y年M月d日", "y/M/d"],
    time: ["HH:mm:ss", "HH:mm"],
    datetime: "{1} {0}",
    decimal: ".",
    group: ",",
    min_grouping: 1,
    group2: 3,
    currency: "¤#",
    percent: "#%",
    digits: None,
};

static ZH_HANS: LocaleData = LocaleData {
    tag: "zh-Hans",
    name: "简体中文",
    ..ZH
};

/// Every entry, by tag (sorted for lookup).
static ALL: &[&LocaleData] = &[
    &AR, &BN, &DE, &EN, &EN_GB, &ES, &FR, &HE, &HI, &IT, &NL, &PL, &PT, &SW, &ZH, &ZH_HANS,
];

/// The data for `tag`: an exact entry (`en-GB`), else its language's
/// (`de` for `de-AT`), else `None`.
pub fn find(tag: &str) -> Option<&'static LocaleData> {
    let exact = ALL
        .iter()
        .find(|d| d.tag.eq_ignore_ascii_case(tag))
        .copied();
    exact.or_else(|| {
        let lang = tag.split(['-', '_']).next().unwrap_or(tag);
        ALL.iter()
            .find(|d| d.tag.eq_ignore_ascii_case(lang))
            .copied()
    })
}

/// The data for `tag`, or English's.
pub fn for_tag(tag: &str) -> &'static LocaleData {
    find(tag).unwrap_or(&EN)
}

/// Languages written right to left (whether or not the engine has their
/// formatting data).
pub fn is_rtl(tag: &str) -> bool {
    let lang = tag.split(['-', '_']).next().unwrap_or(tag);
    matches!(
        lang.to_ascii_lowercase().as_str(),
        "ar" | "he" | "fa" | "ur" | "ps" | "yi" | "dv" | "ckb" | "sd" | "ug"
    )
}

/// Currency symbol and the number of fraction digits it is written with
/// (ISO 4217). Codes not listed are written as the code.
pub fn currency(code: &str) -> (&str, usize) {
    match code {
        "USD" => ("$", 2),
        "EUR" => ("€", 2),
        "GBP" => ("£", 2),
        "JPY" => ("¥", 0),
        "CNY" => ("CN¥", 2),
        "KRW" => ("₩", 0),
        "INR" => ("₹", 2),
        "PLN" => ("zł", 2),
        "CZK" => ("Kč", 2),
        "CHF" => ("CHF", 2),
        "SEK" | "NOK" => ("kr", 2),
        "DKK" => ("kr.", 2),
        "CAD" => ("CA$", 2),
        "AUD" => ("A$", 2),
        "NZD" => ("NZ$", 2),
        "BRL" => ("R$", 2),
        "MXN" => ("MX$", 2),
        "RUB" => ("₽", 2),
        "UAH" => ("₴", 2),
        "TRY" => ("₺", 2),
        "ILS" => ("₪", 2),
        "AED" => ("د.إ.\u{200f}", 2),
        "SAR" => ("ر.س.\u{200f}", 2),
        "EGP" => ("ج.م.\u{200f}", 2),
        _ => (code, 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_by_tag_and_language() {
        assert_eq!(for_tag("en-GB").date[3], "dd/MM/y");
        assert_eq!(for_tag("de-AT").tag, "de");
        assert_eq!(for_tag("xx").tag, "en");
        assert!(find("xx").is_none());
        assert!(for_tag("ar").rtl && is_rtl("ar-EG") && is_rtl("fa") && !is_rtl("pl"));
        assert!(ALL.windows(2).all(|w| w[0].tag < w[1].tag));
    }
}
