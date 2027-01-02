### A TEST FIXTURE, not a shipped language: Polish exercises plural rules
### with four categories (one, few, many, other), which the shipped
### catalogues do not. Read by `i18n::tests` as a site's catalogue would
### be. Machine-drafted; not reviewed.

-brand = Hammerwright

## Site pages

all = Wszystkie
breadcrumb = Ścieżka nawigacji
browse = Przeglądaj
built-with = Zbudowano w
chart = Wykres
clear = Wyczyść
close = Zamknij
data = Dane
filter = Filtruj
filter-by = Filtruj według: { $vocabulary }
form-back = Wstecz
form-choose = Wybierz…
form-required = (wymagane)
form-step-done = (gotowe)
form-steps = Kroki
gallery = Galeria
get-started = Zacznij
home-latest = Najnowsze
label = Etykieta
leave-empty = Zostaw to pole puste
menu = Menu
nav-main = Główna
next = Dalej
not-found-home = Przejdź na stronę główną
not-found-text = Pod tym adresem nie ma strony. Mogła zostać przeniesiona albo link zawiera literówkę.
not-found-title = Nie znaleziono strony
nothing-to-show = Nic do pokazania.
nothing-yet = Nic tu jeszcze nie ma.
on-this-page = Na tej stronie
open = Otwórz
open-as-page = (otwórz jako stronę)
page-of = Strona { $page } z { $pages }
pagination = Stronicowanie
pagination-newer = ← Nowsze
pagination-older = Starsze →
previous = Wstecz
previous-and-next = Poprzednia i następna
related = Powiązane
search = Szukaj
search-corrected = Wyświetlane są wyniki dla „{ $query }”.
search-exactly = Szukaj dokładnie „{ $query }”
search-more = Więcej wyników
search-needs-js = Wyszukiwanie w tej witrynie wymaga JavaScriptu.
search-pages = Strony wyników
search-previous = Poprzednie wyniki
search-results =
    { $count ->
        [0] Brak wyników dla „{ $query }”
        [one] { $count } wynik dla „{ $query }”
        [few] { $count } wyniki dla „{ $query }”
        [many] { $count } wyników dla „{ $query }”
       *[other] { $count } wyniku dla „{ $query }”
    }
search-try-other = Spróbuj innych lub mniej licznych słów.
skip-to-content = Przejdź do treści
table-none = brak
table-range = { $first }–{ $last } z { $total }
value = Wartość

## Account pages

account-admin = Panel
account-profile = Profil
ask-new-link = Poproś o nowy link
back-to-sign-in = Wróć do logowania
change-password = Zmień hasło
change-your-password = Zmień swoje hasło
check-email = Sprawdź pocztę
confirm-link-invalid = Ten link potwierdzający jest nieważny: został już użyty albo wygasł. Zaloguj się, aby dostać nowy.
continue = Dalej
create-account = Załóż konto
create-account-button = Załóż konto
current-password = Obecne hasło
email-address = Adres e-mail
forgot-password = Nie pamiętasz hasła?
form-expired = Formularz wygasł
form-expired-text = Ten formularz nie został przyjęty: brakuje w nim tokenu bezpieczeństwa, token jest nieaktualny albo formularz wysłano z innej witryny. Wróć, odśwież stronę i spróbuj ponownie.
form-not-accepted = Ten formularz nie został przyjęty.
have-account = Masz już konto?
link-not-valid = Link jest nieważny
login-invalid = Adres e-mail lub hasło są nieprawidłowe.
login-limited = Zbyt wiele nieudanych prób. Odczekaj 15 minut i spróbuj ponownie albo zresetuj hasło.
mail-reset-button = Wybierz nowe hasło
name = Imię i nazwisko
new-password = Nowe hasło
new-password-again = Powtórz nowe hasło
notice-logout = Wylogowano.
notice-name = Zapisano imię i nazwisko.
notice-oidc-already = To logowanie było już połączone z Twoim kontem.
notice-oidc-last = Nie odłączono: Twoje konto nie ma hasła, więc to jedyny sposób logowania. Najpierw ustaw hasło (użyj „Nie pamiętasz hasła?” na stronie logowania).
notice-oidc-linked = Dostawca logowania został połączony z Twoim kontem.
notice-oidc-unlinked = Dostawca logowania został odłączony.
notice-password = Hasło zostało zmienione. Inne urządzenia zostały wylogowane.
notice-preferences = Zapisano język i strefę czasową.
notice-reset = Hasło zostało zmienione. Zaloguj się nowym hasłem.
notice-totp-off = Logowanie dwuetapowe jest wyłączone.
notice-totp-on = Logowanie dwuetapowe jest włączone.
notice-verified = Adres e-mail został potwierdzony. Zaloguj się, aby kontynuować.
or-sign-in-with = Albo zaloguj się przez
password = Hasło
password-help-words = Co najmniej 12 znaków. Kilka niezwiązanych słów to dobre hasło.
password-length-help = Co najmniej 12 znaków.
profile-language = Język
profile-language-heading = Język i strefa czasowa
profile-language-help = Język tych stron i poczty, którą wysyła witryna, oraz strefa czasowa, w której pokazywane są godziny.
profile-save-language = Zapisz język i strefę czasową
profile-site-default = Domyślny dla witryny
profile-this = To pole
profile-time-zone = Strefa czasowa
profile-time-zone-help = Nazwa strefy czasowej, np. Europe/Warsaw albo America/New_York; puste pole oznacza strefę witryny.
profile-time-zone-unknown = Nie ma strefy czasowej o tej nazwie.
register-limited = Z Twojej sieci założono ostatnio zbyt wiele kont. Spróbuj później.
reset-link-invalid = Ten link do resetu hasła jest nieważny, został już użyty albo wygasł.
reset-sent = Jeśli istnieje konto o tym adresie, wysłaliśmy na niego link do wyboru nowego hasła. Działa jeden raz, przez godzinę.
reset-your-password = Zresetuj hasło
save-name = Zapisz imię i nazwisko
send-reset-link = Wyślij link do resetu
set-password = Ustaw hasło
sign-in = Zaloguj się
sign-in-with = Zaloguj się przez { $provider }
sign-out = Wyloguj się
sso-heading = Dostawcy logowania
sso-last = Twoje konto nie ma hasła: zostaw połączonego co najmniej jednego dostawcę albo ustaw hasło przez „Nie pamiętasz hasła?” na stronie logowania.
sso-link = Połącz z { $provider }
sso-linked = połączono
sso-no-longer-offered = ta witryna już go nie oferuje
sso-not-linked = nie połączono.
sso-text = Loguj się innym swoim kontem, bez hasła w tej witrynie.
sso-unlink = Odłącz { $provider }
this-password = To hasło
totp-code = Kod z aplikacji
totp-code-app = Kod z aplikacji uwierzytelniającej
totp-heading = Logowanie dwuetapowe
totp-key = Klucz:
totp-limited = Zbyt wiele nieudanych prób. Odczekaj 15 minut i zaloguj się ponownie.
totp-off-text = Wyłączone. Aby je włączyć, zeskanuj ten kod aplikacją uwierzytelniającą (albo dodaj klucz ręcznie, oparty na czasie), a potem wpisz kod, który pokaże.
totp-on-text = Włączone. Przy logowaniu potrzebny jest kod z aplikacji uwierzytelniającej.
totp-password-to-off = Twoje hasło, aby je wyłączyć
totp-qr-caption = Kod QR z kluczem logowania dwuetapowego
totp-the-code = Kod
totp-turn-off = Wyłącz logowanie dwuetapowe
totp-turn-on = Włącz logowanie dwuetapowe
totp-unavailable = Wyłączone. Logowanie dwuetapowe nie jest jeszcze dostępne w tej witrynie.
totp-wrong = Ten kod jest nieprawidłowy. Użyj bieżącego kodu z aplikacji.
your-name = Twoje imię i nazwisko
your-profile = Twój profil

## Errors

no-such-page = Nie ma takiej strony.
not-found = Nie znaleziono
server-error-text = Serwer nie zdołał dokończyć tego żądania. Spróbuj ponownie za chwilę.
something-wrong = Coś poszło nie tak
unavailable-retry =
    { $unit ->
        [moment] Spróbuj ponownie za chwilę.
        [seconds]
            { $n ->
                [one] Spróbuj ponownie za około { $n } sekundę.
                [few] Spróbuj ponownie za około { $n } sekundy.
               *[many] Spróbuj ponownie za około { $n } sekund.
            }
       *[minutes]
            { $n ->
                [one] Spróbuj ponownie za około { $n } minutę.
                [few] Spróbuj ponownie za około { $n } minuty.
               *[many] Spróbuj ponownie za około { $n } minut.
            }
    }
unavailable-text = { $what } — chwilowo niedostępne. Reszta witryny działa.
unavailable-title = Chwilowo niedostępne
unavailable-what =
    { $compartment ->
        [health] Kontrola stanu
        [sign-in] Logowanie
        [forms] Wysyłanie tego formularza
        [payments] Sklep
        [search] Wyszukiwanie
        [realtime] Aktualizacje na żywo
        [api] API
        [editing] Edycja
        [jobs] Praca w tle
        [mail] Wysyłanie poczty
        [webhooks] Webhooki
        [sharing] Kanały i karty społecznościowe
       *[other] Ta strona
    }

## Mail

mail-copy-link = Albo skopiuj ten adres do przeglądarki: { $link }
mail-decision-approved-text = { $who } zatwierdza i publikuje: { $kind } { $title }.
mail-decision-back-text = { $who } odsyła do poprawek: { $kind } { $title }.
mail-decision-changes = Potrzebne zmiany
mail-decision-note = Uwaga: { $note }
mail-decision-published = Opublikowano
mail-hello = Dzień dobry,
mail-hello-name = Dzień dobry, { $name },
mail-ignore = Jeśli to nie Ty, zignoruj tę wiadomość.
mail-link-once = Link działa jeden raz i wygasa za { $minutes } min.
mail-link-once-hours = Link działa jeden raz i wygasa za { $hours } godz.
mail-notify-subject = Nowe: { $form } nr { $id }
mail-notify-text = Do { $site } dotarło nowe zgłoszenie ({ $form }) { $at } (nr { $id }).
mail-open-in-admin = Otwórz w panelu
mail-preview = Podgląd
mail-receipt-keep = Zachowaj tę wiadomość na przyszłość.
mail-receipt-reference = Numer: { $id }
mail-receipt-subject = Otrzymaliśmy Twoje zgłoszenie ({ $form }, nr { $id })
mail-receipt-text = dziękujemy. To potwierdzenie zgłoszenia ({ $form }) wysłanego do { $site } { $at }.
mail-receipt-title = Potwierdzenie nr { $id }
mail-receipt-what = Co wysłano
mail-received-at = Otrzymano { $at }.
mail-reset-ignore = Jeśli to nie Ty, zignoruj tę wiadomość: Twoje hasło się nie zmieni.
mail-reset-link-intro = Otwórz ten link, aby wybrać nowe hasło. Działa jeden raz i wygasa za { $minutes } min:
mail-reset-subject = Zresetuj hasło w { $site }
mail-reset-text = ktoś (mamy nadzieję, że Ty) poprosił o zresetowanie hasła do Twojego konta w { $site }.
mail-review-in-admin = Sprawdź w panelu
mail-review-note = Uwaga od autora: { $note }
mail-review-subject = Prośba o sprawdzenie: { $title }
mail-review-text = { $who } prosi o sprawdzenie przed publikacją: { $kind } { $title }.
mail-review-title = Prośba o sprawdzenie
mail-see-in-admin = Zobacz w panelu
mail-sent-by = Wysłano przez { $site }
mail-verify-button = Potwierdź mój adres
mail-verify-subject = Potwierdź adres e-mail w { $site }
mail-verify-text = potwierdź ten adres e-mail, aby logować się w { $site }.
mail-verify-title = Potwierdź adres e-mail
mail-welcome-confirm = potwierdź ten adres e-mail, aby dokończyć zakładanie konta w { $site }.
mail-welcome-ignore = Jeśli to nie Ty zakładasz konto, zignoruj tę wiadomość.
mail-welcome-ignore-remove = Jeśli to nie Ty zakładasz konto, zignoruj tę wiadomość albo odpisz, a je usuniemy.
mail-welcome-ready = Twoje konto w { $site } jest gotowe. Zaloguj się na { $url } tym adresem e-mail.
mail-welcome-ready-html = Twoje konto w { $site } jest gotowe.
mail-welcome-reply-remove = Jeśli to nie Ty zakładasz konto, odpisz na tę wiadomość, a je usuniemy.
mail-welcome-subject = Witamy w { $site }
mail-welcome-title = Witamy
mail-welcome-with-address = tym adresem e-mail.

## Admin (the screens used most; the rest falls back to English)

admin-accounts = Konta
admin-action = Działanie
admin-actions = Działania
admin-add-a-block = Dodaj blok
admin-add-block = Dodaj blok
admin-admin = panel
admin-any = Dowolny
admin-anyone = Ktokolwiek
admin-api-tokens = Tokeny API
admin-app-models = Modele aplikacji
admin-apply-to-the-selected-items = Zastosuj do zaznaczonych
admin-approve-and-publish = Zatwierdź i opublikuj
admin-audit-log = Dziennik zmian
admin-cancel = Anuluj
admin-clear-the-filter = Wyczyść filtr
admin-conflict = { $who } zapisał(a) ten element ({ $type }) w czasie Twojej edycji.
admin-conflict-same = Twoja wersja i obecna wersja mają te same wartości pól.
admin-conflict-same-status = Twoja wersja i obecna wersja mają te same wartości pól, ale inny status.
admin-conflict-versions = Zaczęto od wersji { $expected }; obecnie jest to wersja { $current }. Nic nie zostało nadpisane, a Twoje zmiany są nadal w formularzu poniżej.
admin-content = Treść
admin-control-room = Sterownia
admin-created-by = Utworzone przez
admin-current-version = Obecna wersja
admin-delete = Usuń
admin-delete-history-kept = Historia zostaje zachowana.
admin-delete-page-removed = Jego strona { $url } zniknie z witryny.
admin-delete-question = Usunąć { $type } { $title } (wersja { $version }, { $status })?
admin-draft = Szkic
admin-draft-not-on-site = Szkic: nie ma go w witrynie.
admin-draft-not-on-the-site = Szkic (nie ma go w witrynie)
admin-draft-send = Szkic: nie ma go w witrynie. Gdy będzie gotowy, wyślij go do sprawdzenia; zajrzy do niego ktoś, kto może go opublikować.
admin-drafts = Szkice
admin-edit = Edytuj
admin-export-as-csv = Eksportuj do CSV
admin-field = Pole
admin-forms = Formularze
admin-history = Historia
admin-import-from-csv = Importuj z CSV
admin-jobs = Zadania
admin-list-caption =
    { $count ->
        [one] { $count } element ({ $type }), strona { $page } z { $pages }
        [few] { $count } elementy ({ $type }), strona { $page } z { $pages }
        [many] { $count } elementów ({ $type }), strona { $page } z { $pages }
       *[other] { $count } elementu ({ $type }), strona { $page } z { $pages }
    }
admin-media = Media
admin-move-down = Przesuń w dół
admin-move-up = Przesuń w górę
admin-new-item = Nowy: { $type }
admin-next-page = Następna strona
admin-no-blocks-yet = Nie ma jeszcze bloków.
admin-no-items = Brak elementów.
admin-no-items-match = Żaden element nie pasuje.
admin-none = (brak)
admin-not-published = nieopublikowane
admin-not-saved-because = Nie zapisano: { $why }.
admin-not-saved-fields = Nie zapisano: popraw zaznaczone pola.
admin-notice-approved = Zatwierdzono i opublikowano.
admin-notice-created = Utworzono.
admin-notice-deleted = Usunięto.
admin-notice-restored = Przywrócono. To jest teraz obecna wersja.
admin-notice-saved = Zapisano. Opublikowane strony zostaną za chwilę przepisane.
admin-notice-submitted = Wysłano do sprawdzenia. Recenzenci zostali powiadomieni.
admin-notice-returned = Odesłano do poprawek. Autor został powiadomiony.
admin-notice-withdrawn = Wycofano prośbę o sprawdzenie.
admin-on-the-site = W witrynie
admin-orders = Zamówienia
admin-preview = Podgląd w układzie witryny
admin-preview-draft = Podgląd szkicu w układzie witryny
admin-previous-page = Poprzednia strona
admin-publish = Opublikuj
admin-published = Opublikowano.
admin-publishing = Publikowanie
admin-read-only = (tylko do odczytu)
admin-read-only-type = Twoje role pozwalają czytać ten element ({ $type }), ale nie zmieniać go.
admin-redirects = Przekierowania
admin-review = Do sprawdzenia
admin-roles = Role
admin-save = Zapisz
admin-save-my-version = Zapisz moją wersję
admin-search-titles = Szukaj w tytułach
admin-select = Zaznacz
admin-send-for-review = Wyślij do sprawdzenia
admin-sent-by-who = , wysłane przez { $who }
admin-separate-terms-with-commas = Oddzielaj terminy przecinkami.
admin-signed-in-as = Zalogowano jako { $name } ({ $email }).
admin-signed-in-roles = Zalogowano jako { $name } ({ $email }), role: { $roles }.
admin-slug = Adres (slug)
admin-slug-empty = Zostaw puste, aby utworzyć go z tytułu.
admin-slug-help = Część adresu strony.
admin-slug-moves = Zmiana przenosi stronę.
admin-someone = Ktoś
admin-taxonomy = Taksonomia
admin-title = Tytuł
admin-type = Typ
admin-unpublish = Wycofaj publikację
admin-updated = Zmieniono
admin-version = Wersja
admin-version-status = Wersja { $version }, { $status }, zmieniono
admin-view-on-the-site = Zobacz w witrynie
admin-view-site = Zobacz witrynę
admin-waiting-for-review = Czeka na sprawdzenie
admin-webhooks = Webhooki
admin-your-changes-were-not-saved = Twoje zmiany nie zostały zapisane
admin-your-roles-cannot-publish-or = (Twoje role nie pozwalają publikować ani wycofywać publikacji)
admin-your-roles-do-not-show-any-content = Twoje role nie pokazują żadnych typów treści.
admin-your-version = Twoja wersja
items = Elementy
remove = Usuń
status = Status
status-draft = szkic
status-published = opublikowane
