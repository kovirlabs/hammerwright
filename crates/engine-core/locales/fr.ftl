### Texte de Hammerwright en français.
### MACHINE-DRAFTED FIRST PASS: drafted by a machine and not yet reviewed
### by a fluent speaker. Review it before relying on it (DECISIONS.md,
### "Internationalisation"; docs: "Languages").
### Covers the visitors' pages, account pages, mail, errors and the
### admin's main screens; anything missing is shown in English and listed
### by `engine doctor`. French plural categories: one (0 and 1) and other.

-brand = Hammerwright

## Site pages

all = Tout
breadcrumb = Fil d’Ariane
browse = Parcourir
built-with = Réalisé avec
chart = Graphique
clear = Effacer
close = Fermer
data = Données
filter = Filtrer
filter-by = Filtrer par { $vocabulary }
form-back = Retour
form-choose = Choisir…
form-required = (obligatoire)
form-step-done = (terminé)
form-steps = Étapes
gallery = Galerie
get-started = Commencer
home-latest = Derniers ajouts
label = Libellé
leave-empty = Laissez ce champ vide
menu = Menu
nav-main = Principale
next = Suivant
not-found-home = Aller à la page d’accueil
not-found-text = Il n’y a pas de page à cette adresse. Elle a peut-être été déplacée, ou le lien contient une faute de frappe.
not-found-title = Page introuvable
nothing-to-show = Rien à afficher.
nothing-yet = Rien ici pour l’instant.
on-this-page = Sur cette page
open = Ouvrir
open-as-page = (ouvrir comme une page)
page-of = Page { $page } sur { $pages }
pagination = Pagination
pagination-newer = ← Plus récents
pagination-older = Plus anciens →
previous = Précédent
previous-and-next = Précédent et suivant
related = Voir aussi
search = Rechercher
search-more = Plus de résultats
search-needs-js = La recherche sur ce site nécessite JavaScript.
search-pages = Pages de résultats
search-previous = Résultats précédents
search-results =
    { $count ->
        [0] Aucun résultat pour « { $query } »
        [one] { $count } résultat pour « { $query } »
       *[other] { $count } résultats pour « { $query } »
    }
search-try-other = Essayez d’autres mots, ou moins de mots.
skip-to-content = Aller au contenu
table-none = aucun
table-range = { $first }–{ $last } sur { $total }
value = Valeur

## Account pages

account-admin = Administration
account-deleted-person = compte supprimé
account-profile = Profil
ask-new-link = Demander un nouveau lien
back-to-sign-in = Retour à la connexion
change-password = Changer le mot de passe
change-your-password = Changer votre mot de passe
check-email = Consultez votre messagerie
confirm-link-invalid = Ce lien de confirmation n’est pas valide : il a déjà servi ou il a expiré. Connectez-vous pour en recevoir un nouveau.
continue = Continuer
create-account = Créer un compte
create-account-button = Créer le compte
current-password = Mot de passe actuel
email-address = Adresse e-mail
forgot-password = Mot de passe oublié ?
form-expired = Formulaire expiré
form-expired-text = Ce formulaire n’a pas été accepté : il lui manque son jeton de sécurité, le jeton a expiré, ou il a été envoyé depuis un autre site. Revenez en arrière, rechargez la page et réessayez.
form-not-accepted = Ce formulaire n’a pas été accepté.
have-account = Vous avez déjà un compte ?
link-not-valid = Lien non valide
login-invalid = L’adresse e-mail ou le mot de passe est incorrect.
login-limited = Trop de tentatives échouées. Attendez 15 minutes et réessayez, ou réinitialisez votre mot de passe.
mail-reset-button = Choisir un nouveau mot de passe
name = Nom
new-password = Nouveau mot de passe
new-password-again = Nouveau mot de passe, à nouveau
notice-logout = Vous êtes déconnecté.
notice-name = Votre nom a été enregistré.
notice-oidc-already = Cette connexion était déjà liée à votre compte.
notice-oidc-last = Pas de dissociation : votre compte n’a pas de mot de passe, c’est donc votre seul moyen de vous connecter. Définissez d’abord un mot de passe (avec « Mot de passe oublié ? » sur la page de connexion).
notice-oidc-linked = Le fournisseur de connexion est lié à votre compte.
notice-oidc-unlinked = Le fournisseur de connexion a été dissocié.
notice-password = Votre mot de passe a été changé. Les autres appareils ont été déconnectés.
notice-preferences = Votre langue et votre fuseau horaire ont été enregistrés.
notice-reset = Votre mot de passe a été changé. Connectez-vous avec le nouveau.
notice-totp-off = La connexion en deux étapes est désactivée.
notice-totp-on = La connexion en deux étapes est activée.
notice-verified = Votre adresse e-mail est confirmée. Connectez-vous pour continuer.
or-sign-in-with = Ou connectez-vous avec
password = Mot de passe
password-help-words = Au moins 12 caractères. Quelques mots sans rapport entre eux font un bon mot de passe.
password-length-help = Au moins 12 caractères.
profile-language = Langue
profile-language-heading = Langue et fuseau horaire
profile-language-help = La langue de ces pages et des e-mails que le site vous envoie, et le fuseau horaire dans lequel les heures sont affichées.
profile-save-language = Enregistrer la langue et le fuseau horaire
profile-site-default = Celui du site
profile-this = Ce champ
profile-time-zone = Fuseau horaire
profile-time-zone-help = Un nom de fuseau horaire comme Europe/Paris ou America/Montreal ; vide pour celui du site.
profile-time-zone-unknown = Aucun fuseau horaire ne porte ce nom.
register-limited = Trop de comptes ont été créés récemment depuis votre réseau. Réessayez plus tard.
reset-link-invalid = Ce lien de réinitialisation n’est pas valide, a déjà servi ou a expiré.
reset-sent = Si un compte existe pour cette adresse, un lien pour choisir un nouveau mot de passe est en route. Il fonctionne une fois, pendant une heure.
reset-your-password = Réinitialiser votre mot de passe
save-name = Enregistrer le nom
send-reset-link = Envoyer un lien de réinitialisation
set-password = Enregistrer le mot de passe
sign-in = Se connecter
sign-in-with = Se connecter avec { $provider }
sign-out = Se déconnecter
sso-heading = Fournisseurs de connexion
sso-last = Votre compte n’a pas de mot de passe : gardez au moins un fournisseur lié, ou définissez un mot de passe avec « Mot de passe oublié ? » sur la page de connexion.
sso-link = Lier { $provider }
sso-linked = lié
sso-no-longer-offered = ce site ne le propose plus
sso-not-linked = non lié.
sso-text = Connectez-vous avec un autre compte que vous avez, sans votre mot de passe d’ici.
sso-unlink = Dissocier { $provider }
this-password = Ce mot de passe
totp-code = Code de l’application
totp-code-app = Code de votre application d’authentification
totp-heading = Connexion en deux étapes
totp-key = Clé :
totp-limited = Trop de tentatives échouées. Attendez 15 minutes et reconnectez-vous.
totp-off-text = Désactivée. Pour l’activer, scannez ce code avec une application d’authentification (ou ajoutez la clé à la main, basée sur le temps), puis saisissez le code affiché.
totp-on-text = Activée. La connexion demande un code de votre application d’authentification.
totp-password-to-off = Votre mot de passe, pour la désactiver
totp-qr-caption = Code QR avec votre clé de connexion en deux étapes
totp-the-code = Le code
totp-turn-off = Désactiver la connexion en deux étapes
totp-turn-on = Activer la connexion en deux étapes
totp-unavailable = Désactivée. La connexion en deux étapes n’est pas encore disponible sur ce site.
totp-wrong = Ce code n’est pas correct. Utilisez le code actuel de votre application.
your-name = Votre nom
your-profile = Votre profil

## Errors

no-such-page = Cette page n’existe pas.
not-found = Introuvable
server-error-text = Le serveur n’a pas pu terminer cette requête. Réessayez dans un instant.
something-wrong = Un problème est survenu
unavailable-retry =
    { $unit ->
        [moment] Réessayez dans un instant.
        [seconds] Réessayez dans environ { $n } secondes.
       *[minutes] Réessayez dans environ { $n } minutes.
    }
unavailable-text = { $what } n’est pas disponible pour le moment. Le reste du site fonctionne.
unavailable-title = Momentanément indisponible
unavailable-what =
    { $compartment ->
        [health] La vérification de l’état
        [sign-in] La connexion
        [forms] L’envoi de ce formulaire
        [payments] La boutique
        [search] La recherche
        [realtime] Les mises à jour en direct
        [api] L’API
        [editing] La modification
        [jobs] Le travail en arrière-plan
        [mail] L’envoi d’e-mails
        [webhooks] Les webhooks
        [sharing] Les flux et les cartes de partage
       *[other] Cette page
    }

## Mail

mail-copy-link = Ou copiez cette adresse dans votre navigateur : { $link }
mail-decision-approved-text = { $who } a approuvé et publié { $kind } { $title }.
mail-decision-back-text = { $who } a renvoyé { $kind } { $title } pour modifications.
mail-decision-changes = Modifications demandées
mail-decision-note = Note : { $note }
mail-decision-published = Publié
mail-hello = Bonjour,
mail-hello-name = Bonjour { $name },
mail-ignore = Si vous n’êtes pas à l’origine de cette demande, ignorez ce message.
mail-link-once = Le lien fonctionne une fois et expire dans { $minutes } minutes.
mail-link-once-hours = Le lien fonctionne une fois et expire dans { $hours } heures
mail-notify-subject = Nouveau { $form } n° { $id }
mail-notify-text = Un nouveau { $form } est arrivé sur { $site } le { $at } (n° { $id }).
mail-open-in-admin = L’ouvrir dans l’administration
mail-preview = Aperçu
mail-receipt-keep = Conservez ce message pour vos dossiers.
mail-receipt-reference = Référence : n° { $id }
mail-receipt-subject = Nous avons bien reçu votre { $form } (n° { $id })
mail-receipt-text = merci. Voici votre reçu pour le { $form } envoyé à { $site } le { $at }.
mail-receipt-title = Reçu n° { $id }
mail-receipt-what = Ce que vous avez envoyé
mail-received-at = Reçu le { $at }.
mail-reset-ignore = Si vous n’êtes pas à l’origine de cette demande, ignorez ce message : votre mot de passe ne change pas.
mail-reset-link-intro = Ouvrez ce lien pour choisir un nouveau mot de passe. Il fonctionne une fois et expire dans { $minutes } minutes :
mail-reset-subject = Réinitialisez votre mot de passe sur { $site }
mail-reset-text = quelqu’un (vous, espérons-le) a demandé à réinitialiser le mot de passe de votre compte sur { $site }.
mail-review-in-admin = Le relire dans l’administration
mail-review-note = Sa note : { $note }
mail-review-subject = Relecture demandée : { $title }
mail-review-text = { $who } vous demande de relire { $kind } { $title } avant sa publication.
mail-review-title = Relecture demandée
mail-see-in-admin = Le voir dans l’administration
mail-sent-by = Envoyé par { $site }
mail-verify-button = Confirmer mon adresse
mail-verify-subject = Confirmez votre adresse e-mail sur { $site }
mail-verify-text = confirmez cette adresse e-mail pour vous connecter à { $site }.
mail-verify-title = Confirmez votre adresse e-mail
mail-welcome-confirm = confirmez cette adresse e-mail pour terminer la création de votre compte sur { $site }.
mail-welcome-ignore = Si vous ne l’avez pas créé, ignorez ce message.
mail-welcome-ignore-remove = Si vous ne l’avez pas créé, ignorez ce message ou répondez-y et nous le supprimerons.
mail-welcome-ready = votre compte sur { $site } est prêt. Connectez-vous sur { $url } avec cette adresse e-mail.
mail-welcome-ready-html = votre compte sur { $site } est prêt.
mail-welcome-reply-remove = Si vous ne l’avez pas créé, répondez à ce message et nous le supprimerons.
mail-welcome-subject = Bienvenue sur { $site }
mail-welcome-title = Bienvenue
mail-welcome-with-address = avec cette adresse e-mail.

## Admin (the screens used most; the rest falls back to English)

admin-accounts = Comptes
admin-action = Action
admin-actions = Actions
admin-add-a-block = Ajouter un bloc
admin-add-block = Ajouter le bloc
admin-admin = administration
admin-any = Tous
admin-anyone = Tout le monde
admin-api-tokens = Jetons d’API
admin-app-models = Modèles de l’application
admin-apply-to-the-selected-items = Appliquer aux éléments sélectionnés
admin-approve-and-publish = Approuver et publier
admin-audit-log = Journal des modifications
admin-cancel = Annuler
admin-clear-the-filter = Effacer le filtre
admin-conflict = { $who } a enregistré cet élément ({ $type }) pendant que vous le modifiiez.
admin-conflict-same = Votre version et la version actuelle ont les mêmes valeurs.
admin-conflict-same-status = Votre version et la version actuelle ont les mêmes valeurs, mais pas le même statut.
admin-conflict-versions = Vous êtes parti de la version { $expected } ; c’est maintenant la version { $current }. Rien n’a été écrasé, et vos modifications sont toujours dans le formulaire ci-dessous.
admin-content = Contenu
admin-control-room = Salle de contrôle
admin-created-by = Créé par
admin-current-version = Version actuelle
admin-delete = Supprimer
admin-delete-history-kept = Son historique est conservé.
admin-delete-page-removed = Sa page { $url } est retirée du site.
admin-delete-question = Supprimer { $type } { $title } (version { $version }, { $status }) ?
admin-draft = Brouillon
admin-draft-not-on-site = Brouillon : pas sur le site.
admin-draft-not-on-the-site = Brouillon (pas sur le site)
admin-draft-send = Brouillon : pas sur le site. Quand il est prêt, envoyez-le en relecture ; une personne autorisée à le publier le relira.
admin-drafts = Brouillons
admin-edit = Modifier
admin-export-as-csv = Exporter en CSV
admin-field = Champ
admin-forms = Formulaires
admin-history = Historique
admin-import-from-csv = Importer depuis un CSV
admin-jobs = Tâches
admin-list-caption =
    { $count ->
        [one] { $count } élément ({ $type }), page { $page } sur { $pages }
       *[other] { $count } éléments ({ $type }), page { $page } sur { $pages }
    }
admin-media = Médias
admin-move-down = Descendre
admin-move-up = Monter
admin-new-item = Nouveau : { $type }
admin-next-page = Page suivante
admin-no-blocks-yet = Aucun bloc pour l’instant.
admin-no-items = Aucun élément.
admin-no-items-match = Aucun élément ne correspond.
admin-none = (aucun)
admin-not-published = non publié
admin-not-saved-because = Non enregistré : { $why }.
admin-not-saved-fields = Non enregistré : corrigez les champs signalés ci-dessous.
admin-notice-approved = Approuvé et publié.
admin-notice-created = Créé.
admin-notice-deleted = Supprimé.
admin-notice-restored = Restauré. C’est maintenant la version actuelle.
admin-notice-saved = Enregistré. Les pages publiées sont réécrites dans un instant.
admin-notice-submitted = Envoyé en relecture. Les relecteurs ont été prévenus.
admin-notice-returned = Renvoyé pour modifications. L’auteur a été prévenu.
admin-notice-withdrawn = Demande de relecture retirée.
admin-on-the-site = Sur le site
admin-orders = Commandes
admin-preview = Aperçu dans la mise en page du site
admin-preview-draft = Aperçu du brouillon dans la mise en page du site
admin-previous-page = Page précédente
admin-publish = Publier
admin-published = Publié.
admin-publishing = Publication
admin-read-only = (lecture seule)
admin-read-only-type = Vos rôles vous permettent de lire cet élément ({ $type }), mais pas de le modifier.
admin-redirects = Redirections
admin-review = Relecture
admin-role-confirm = Confirmer avec un second identifiant
admin-role-confirm-code = Ou saisissez un de vos codes de récupération (il sera consommé)
admin-role-confirm-code-button = Confirmer avec le code
admin-role-confirm-host = Avec un code du terminal du serveur
admin-role-confirm-host-button = Confirmer avec le code du serveur
admin-role-confirm-host-code = Code du terminal du serveur
admin-role-confirm-host-intro = Dans le dossier du site sur le serveur, lancez la commande ci-dessous. Elle affiche un code qui confirme uniquement ce changement, une seule fois, dans les { $minutes } minutes. Tous les administrateurs sont prévenus.
admin-role-confirm-intro = Vous êtes le seul administrateur à pouvoir approuver ceci. Confirmez-le avec un identifiant autre que celui que vous venez d’utiliser : une autre clé d’accès ou, après une clé d’accès, un de vos codes de récupération ou un code obtenu depuis le terminal du serveur.
admin-role-confirm-passkey = Utiliser une autre clé d’accès
admin-roles = Rôles
admin-save = Enregistrer
admin-save-my-version = Enregistrer ma version
admin-search-titles = Rechercher dans les titres
admin-select = Sélectionner
admin-send-for-review = Envoyer en relecture
admin-sent-by-who = , envoyé par { $who }
admin-separate-terms-with-commas = Séparez les termes par des virgules.
admin-signed-in-as = Connecté en tant que { $name } ({ $email }).
admin-signed-in-roles = Connecté en tant que { $name } ({ $email }), rôles : { $roles }.
admin-slug = Slug
admin-slug-empty = Laissez vide pour le créer à partir du titre.
admin-slug-help = Partie de l’adresse de la page.
admin-slug-moves = Le changer déplace la page.
admin-someone = Quelqu’un
admin-taxonomy = Taxonomie
admin-title = Titre
admin-type = Type
admin-unpublish = Dépublier
admin-updated = Mis à jour
admin-upload-busy = Le serveur ne peut pas recevoir le fichier pour le moment. Nouvel essai sous peu.
admin-upload-cancel = Annuler
admin-upload-cancelled = Envoi annulé.
admin-upload-continue = Continuer
admin-upload-detail = { $percent } % : { $sent } sur { $total } envoyés
admin-upload-expired = La partie déjà envoyée n’existe plus : les envois inachevés sont gardés 24 heures. Appuyez sur Continuer pour renvoyer le fichier depuis le début.
admin-upload-failed = L’envoi n’a pas abouti. Appuyez sur Continuer pour réessayer. Ce qui a déjà été envoyé est conservé.
admin-upload-finishing = Tout est envoyé. Le serveur vérifie le fichier.
admin-upload-full = Le serveur n’a pas de place pour ce fichier pour le moment. Prévenez la personne qui gère le site. Ce qui a déjà été envoyé est gardé 24 heures : appuyez sur Continuer pour réessayer.
admin-upload-large = Ce fichier est trop volumineux. La limite est de { $max } Mo.
admin-upload-lost = La connexion a été perdue. Nouvel essai sous peu.
admin-upload-many = Il y a trop d’envois inachevés. Réessayez dans une heure.
admin-upload-offline = Toujours pas de connexion. Ce qui a déjà été envoyé est gardé 24 heures. Appuyez sur Continuer une fois de nouveau en ligne.
admin-upload-original = Envoyer l’original
admin-upload-original-help = Sinon, les grandes photos sont d’abord réduites sur cet appareil, ce qui économise du temps et des données.
admin-upload-pause = Pause
admin-upload-paused = En pause. Ce qui a déjà été envoyé est gardé 24 heures.
admin-upload-progress = Progression de l’envoi
admin-upload-refused = Le serveur a refusé ce fichier. Il doit s’agir d’un JPEG, PNG, GIF, WebP ou PDF non endommagé, et une image peut compter au plus { $max } millions de pixels.
admin-upload-sending = Envoi en cours.
admin-upload-sending-percent = Envoi en cours : { $percent } %.
admin-upload-session = Votre session a pris fin. Reconnectez-vous et choisissez le même fichier pour continuer.
admin-upload-shrinking = Réduction de la photo.
admin-upload-signin = Se reconnecter
admin-upload-smaller = Photo réduite : { $after } au lieu de { $before }.
admin-upload-unreadable = Ce fichier n’a pas pu être lu. Choisissez-le à nouveau.
admin-upload-waiting = Un envoi n’est pas terminé : { $percent } % est arrivé. Choisissez de nouveau le même fichier pour continuer. Un autre fichier commence un nouvel envoi.
admin-version = Version
admin-version-status = Version { $version }, { $status }, mis à jour
admin-view-on-the-site = Voir sur le site
admin-view-site = Voir le site
admin-waiting-for-review = En attente de relecture
admin-webhooks = Webhooks
admin-your-changes-were-not-saved = Vos modifications n’ont pas été enregistrées
admin-your-roles-cannot-publish-or = (vos rôles ne peuvent ni publier ni dépublier)
admin-your-roles-do-not-show-any-content = Vos rôles ne donnent accès à aucun type de contenu.
admin-your-version = Votre version
items = Éléments
remove = Retirer
status = Statut
status-draft = brouillon
status-published = publié

# The Site maintenance page (D039).
admin-maintenance = Maintenance du site
admin-maintenance-intro = Ces actions gardent le site en bon état. Chacune s’exécute en arrière-plan avec une faible priorité, ne peut pas mettre le site hors service et est consignée dans le journal des modifications.
admin-maintenance-rerender-all = Régénérer toutes les pages
admin-maintenance-rerender-all-hint = Génère de nouveau chaque page publiée à partir du contenu et l’écrit.
admin-maintenance-rerender-tags = Régénérer les pages par étiquette
admin-maintenance-rerender-tags-hint = Génère de nouveau seulement les pages dont le dernier rendu a enregistré l’une de ces étiquettes de cache.
admin-maintenance-tags = Étiquettes de cache, séparées par des espaces (par exemple c:article)
admin-maintenance-repair = Vérifier et réparer les fichiers publiés
admin-maintenance-repair-hint = Compare chaque fichier publié avec ce qui a été enregistré lors de sa publication, et réécrit les fichiers manquants ou abîmés.
admin-maintenance-reindex = Reconstruire les index de recherche et d’étiquettes
admin-maintenance-reindex-hint = Reconstruit à partir du contenu l’index de recherche et la liste des étiquettes de chaque page. Seules les pages qui diffèrent sont écrites.
admin-maintenance-clear-caches = Vider les caches de rendu
admin-maintenance-clear-caches-hint = Supprime les parties de pages gardées en mémoire, pour qu’elles soient générées à neuf. Les fichiers publiés et le CDN ne sont pas touchés.
admin-maintenance-run = Lancer
admin-maintenance-continue = Continuer
admin-maintenance-heavy = Demande une confirmation avec votre clé d’accès.
admin-maintenance-start = Démarrer
admin-maintenance-confirm-hint = Cela peut prendre du temps sur un grand site. Le site continue de servir ses pages pendant ce temps.
admin-maintenance-last = Dernière mise en file { $at } par { $who } : { $status }
admin-maintenance-status-queued = en attente
admin-maintenance-status-running = en cours
admin-maintenance-status-done = terminé
admin-maintenance-status-dead = échoué
admin-maintenance-status-gone = terminé
admin-maintenance-queued = Mis en file. L’action s’exécute en arrière-plan ; cette page indique quand elle est terminée.
admin-maintenance-refused-busy = l’action est déjà en file ou en cours ; rien de plus n’a été mis en file.
admin-maintenance-refused-cooling = l’action a été lancée récemment. Vous pourrez la relancer dans { $minutes } min.
admin-maintenance-refused-shedding = Le serveur est très chargé : la maintenance est suspendue et rien n’a été mis en file. Réessayez plus tard.
admin-maintenance-refused-storage = Le serveur manque presque d’espace de stockage : la maintenance est suspendue et rien n’a été mis en file. L’administrateur de l’hébergement peut libérer de la place.
admin-maintenance-refused-tags = saisissez de 1 à 20 étiquettes de cache, comme c:article ou i:article:3.
admin-maintenance-retry-dead = Relancer les tâches de fond en échec
admin-maintenance-retry-dead-hint = Les tâches qui ont échoué à chaque tentative, comme un e-mail ou la livraison d’un webhook, peuvent être remises en file, toutes celles d’un même type à la fois.
admin-maintenance-no-dead = Aucune tâche de fond n’a échoué.
admin-maintenance-dead-count = En échec : { $n }
admin-maintenance-retry-kind = Tout relancer ({ $kind }) : { $n }
admin-maintenance-kind-webhook = Livraisons de webhooks
admin-maintenance-dead-changed = Les tâches en échec de ce type ont changé depuis l’ouverture de cette page. Vérifiez le nouveau nombre et confirmez à nouveau.
admin-maintenance-cdn-purge = Purger le CDN par étiquette
admin-maintenance-cdn-purge-hint = Demande au CDN de supprimer ses copies des pages qui portent l’une de ces étiquettes de cache, pour que les visiteurs reçoivent des copies à jour. Les fichiers publiés ne sont pas touchés.
admin-maintenance-last-ok = Dernière exécution réussie terminée { $at } :
admin-maintenance-did-checked = Fichiers vérifiés : { $n }
admin-maintenance-did-repaired = Fichiers réparés : { $n }
admin-maintenance-did-unknown = Fichiers que ce stockage n’a pas pu relire : { $n }
admin-maintenance-did-rendered = Pages générées à neuf : { $n }
admin-maintenance-did-deleted = Pages retirées : { $n }
admin-maintenance-did-indexed = Documents indexés pour la recherche : { $n }
admin-maintenance-did-retried = Tâches remises en file : { $n }
admin-maintenance-did-purged = Étiquettes purgées : { $n }

## Translation status (/admin/translations/)
admin-translations = Traductions
admin-tr-forbidden = voir l’état des traductions : il faut un site en plusieurs langues et le droit de voir un type traduisible
admin-tr-intro = Chaque nombre est celui des éléments en { $source } dans cet état pour la langue. Choisissez-en un pour les lister.
admin-tr-by-language = Par langue
admin-tr-list = Éléments et leurs traductions
admin-tr-language = Langue
admin-tr-all-languages = Toutes les langues
admin-tr-type = Type de contenu
admin-tr-state = État
admin-tr-all-states = Tous les états
admin-tr-filter = Afficher
admin-tr-open = Ouvrir les traductions de { $title }
admin-tr-edit-translation = Modifier la traduction
admin-tr-pages = Pages de la liste
admin-tr-newer = Plus récents
admin-tr-older = Plus anciens
admin-tr-none = Aucun élément ne correspond.
admin-tr-state-missing = manquante
admin-tr-state-draft = brouillon
admin-tr-state-out-of-date = pas à jour
admin-tr-state-up-to-date = à jour

## Second factors and sessions per role

second-factor-title = Encore une étape : un second facteur
second-factor-intro = Votre rôle demande plus d’une façon de prouver votre identité. Ajoutez une clé d’accès pour continuer. Vous n’êtes pas encore connecté(e).
second-factor-prove = Votre rôle demande un second facteur. Utilisez votre clé d’accès pour continuer. Vous n’êtes pas encore connecté(e).
second-factor-add-passkey = Ajouter une clé d’accès
second-factor-totp = Ou utilisez un code d’une application d’authentification, avec votre mot de passe
sessions-title = Où votre compte est connecté
sessions-intro = Si vous ne reconnaissez pas une session, fermez-la et changez votre façon de vous connecter.
sessions-this-one = Ce navigateur
sessions-other = Autre session
sessions-unknown-browser = Navigateur inconnu
sessions-address = Adresse { $ip }
sessions-times = Depuis { $from }, dernière utilisation { $seen }
sessions-end = Fermer cette session
sessions-end-one = Fermer la session de { $from }
sessions-end-others = Fermer toutes les autres
sessions-end-all = Fermer toutes les sessions
sessions-ended = La session est fermée.
sessions-others-ended = Toutes vos autres sessions sont fermées.
sessions-none = Aucune session ouverte.
admin-notice-sessions-ended = Les sessions sont fermées.
admin-role-policy = Règles de connexion de chaque rôle
admin-role-policy-hint = Ce que chaque rôle doit fournir pour se connecter, et la durée de ses sessions. Un compte sans rôle suit les règles des membres.
admin-role-policy-for = Règles de connexion : { $role }
admin-role-policy-passkey = Pour enregistrer, il faut avoir utilisé votre clé d’accès dans les dernières minutes.
admin-role-policy-confirm = Utiliser d’abord votre clé d’accès
admin-role-policy-privileged = Demande toujours une clé d’accès.
admin-role-policy-missing = Comptes sans second facteur pour l’instant : { $missing } sur { $accounts }.
admin-role-policy-second-factor = Exiger un second facteur
admin-role-policy-second-factor-hint = Une clé d’accès, ou un mot de passe avec un code d’une application d’authentification si ce site autorise les mots de passe. Les codes envoyés par e-mail et les vérifications d’un fournisseur de connexion ne comptent pas. Les comptes qui n’en ont pas l’ajoutent à leur prochaine requête.
admin-role-policy-session = Durée maximale d’une session, en minutes
admin-role-policy-idle = Durée maximale sans activité, en minutes
admin-role-policy-max = Nombre maximal de sessions à la fois
admin-role-policy-empty-any = Laissez vide pour ne pas limiter. Au-delà, la session la plus ancienne est fermée.
admin-role-policy-empty-host = Laissez vide pour la limite du serveur, { $max }.
admin-role-policy-at-once = Une règle plus stricte s’applique aussi aux personnes déjà connectées, à leur prochaine requête.
admin-role-policy-on = Second facteur exigé.
admin-role-policy-off = Second facteur non exigé.
admin-security-policy-saved = Les règles sont enregistrées. Le changement figure dans le journal d’audit.
admin-no-account-with-address = Aucun compte n’a cette adresse. Saisissez l’adresse complète.
