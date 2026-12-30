### Texto de Hammerwright en español.
### MACHINE-DRAFTED FIRST PASS: drafted by a machine and not yet reviewed
### by a fluent speaker. Review it before relying on it (DECISIONS.md,
### "Internationalisation"; docs: "Languages").
### Covers the visitors' pages, account pages, mail, errors and the
### admin's main screens; anything missing is shown in English and listed
### by `engine doctor`. Spanish plural categories: one and other.

-brand = Hammerwright

## Site pages

all = Todo
breadcrumb = Ruta de navegación
browse = Explorar
built-with = Hecho con
chart = Gráfico
clear = Borrar
close = Cerrar
data = Datos
filter = Filtrar
filter-by = Filtrar por { $vocabulary }
form-back = Atrás
form-choose = Elige…
form-required = (obligatorio)
form-step-done = (hecho)
form-steps = Pasos
gallery = Galería
get-started = Empezar
home-latest = Lo último
label = Etiqueta
leave-empty = Deja este campo vacío
menu = Menú
nav-main = Principal
next = Siguiente
not-found-home = Ir a la página de inicio
not-found-text = No hay ninguna página en esta dirección. Puede que se haya movido o que el enlace esté mal escrito.
not-found-title = Página no encontrada
nothing-to-show = No hay nada que mostrar.
nothing-yet = Todavía no hay nada aquí.
on-this-page = En esta página
open = Abrir
open-as-page = (abrir como página)
page-of = Página { $page } de { $pages }
pagination = Paginación
pagination-newer = ← Más recientes
pagination-older = Más antiguos →
previous = Anterior
previous-and-next = Anterior y siguiente
related = Relacionado
search = Buscar
search-more = Más resultados
search-needs-js = La búsqueda en este sitio necesita JavaScript.
search-pages = Páginas de resultados
search-previous = Resultados anteriores
search-results =
    { $count ->
        [0] No hay resultados para «{ $query }»
        [one] { $count } resultado para «{ $query }»
       *[other] { $count } resultados para «{ $query }»
    }
search-try-other = Prueba con otras palabras o con menos.
skip-to-content = Saltar al contenido
table-none = ninguno
table-range = { $first }–{ $last } de { $total }
value = Valor

## Account pages

account-admin = Administración
account-deleted-person = cuenta eliminada
account-profile = Perfil
ask-new-link = Pedir un enlace nuevo
back-to-sign-in = Volver a iniciar sesión
change-password = Cambiar la contraseña
change-your-password = Cambia tu contraseña
check-email = Revisa tu correo
confirm-link-invalid = Este enlace de confirmación no es válido: ya se usó o ha caducado. Inicia sesión para recibir uno nuevo.
continue = Continuar
create-account = Crear una cuenta
create-account-button = Crear cuenta
current-password = Contraseña actual
email-address = Correo electrónico
forgot-password = ¿Olvidaste tu contraseña?
form-expired = Formulario caducado
form-expired-text = No se aceptó este formulario: le falta su código de seguridad, el código está caducado o se envió desde otro sitio. Vuelve atrás, recarga la página e inténtalo de nuevo.
form-not-accepted = No se aceptó este formulario.
have-account = ¿Ya tienes una cuenta?
link-not-valid = Enlace no válido
login-invalid = El correo electrónico o la contraseña no son correctos.
login-limited = Demasiados intentos fallidos. Espera 15 minutos e inténtalo de nuevo, o restablece tu contraseña.
mail-reset-button = Elegir una contraseña nueva
name = Nombre
new-password = Contraseña nueva
new-password-again = Repite la contraseña nueva
notice-logout = Has cerrado la sesión.
notice-name = Se guardó tu nombre.
notice-oidc-already = Ese inicio de sesión ya estaba vinculado a tu cuenta.
notice-oidc-last = No se desvinculó: tu cuenta no tiene contraseña, así que esta es tu única forma de iniciar sesión. Primero define una contraseña (usa «¿Olvidaste tu contraseña?» en la página de inicio de sesión).
notice-oidc-linked = El proveedor de inicio de sesión está vinculado a tu cuenta.
notice-oidc-unlinked = Se desvinculó el proveedor de inicio de sesión.
notice-password = Se cambió tu contraseña. Se cerró la sesión en los demás dispositivos.
notice-preferences = Se guardaron tu idioma y tu zona horaria.
notice-reset = Se cambió tu contraseña. Inicia sesión con la nueva.
notice-totp-off = El inicio de sesión en dos pasos está desactivado.
notice-totp-on = El inicio de sesión en dos pasos está activado.
notice-verified = Tu correo electrónico está confirmado. Inicia sesión para continuar.
or-sign-in-with = O inicia sesión con
password = Contraseña
password-help-words = Al menos 12 caracteres. Unas cuantas palabras sin relación entre sí son una buena contraseña.
password-length-help = Al menos 12 caracteres.
profile-language = Idioma
profile-language-heading = Idioma y zona horaria
profile-language-help = El idioma de estas páginas y del correo que te envía el sitio, y la zona horaria en la que se muestran las horas.
profile-save-language = Guardar idioma y zona horaria
profile-site-default = El del sitio
profile-this = Este campo
profile-time-zone = Zona horaria
profile-time-zone-help = Un nombre de zona horaria como Europe/Madrid o America/Mexico_City; vacío para la del sitio.
profile-time-zone-unknown = No hay ninguna zona horaria con ese nombre.
register-limited = Se crearon demasiadas cuentas desde tu red hace poco. Inténtalo más tarde.
reset-link-invalid = Este enlace para restablecer la contraseña no es válido, ya se usó o ha caducado.
reset-sent = Si existe una cuenta con esa dirección, le hemos enviado un enlace para elegir una contraseña nueva. Funciona una vez, durante una hora.
reset-your-password = Restablecer tu contraseña
save-name = Guardar el nombre
send-reset-link = Enviar un enlace para restablecerla
set-password = Guardar la contraseña
sign-in = Iniciar sesión
sign-in-with = Iniciar sesión con { $provider }
sign-out = Cerrar sesión
sso-heading = Proveedores de inicio de sesión
sso-last = Tu cuenta no tiene contraseña: deja vinculado al menos un proveedor, o define una contraseña con «¿Olvidaste tu contraseña?» en la página de inicio de sesión.
sso-link = Vincular { $provider }
sso-linked = vinculado
sso-no-longer-offered = este sitio ya no lo ofrece
sso-not-linked = no vinculado.
sso-text = Inicia sesión con otra cuenta que tengas, sin tu contraseña de aquí.
sso-unlink = Desvincular { $provider }
this-password = Esta contraseña
totp-code = Código de la aplicación
totp-code-app = Código de tu aplicación de autenticación
totp-heading = Inicio de sesión en dos pasos
totp-key = Clave:
totp-limited = Demasiados intentos fallidos. Espera 15 minutos e inicia sesión de nuevo.
totp-off-text = Desactivado. Para activarlo, escanea este código con una aplicación de autenticación (o añade la clave a mano, basada en el tiempo) y escribe el código que te muestre.
totp-on-text = Activado. Al iniciar sesión se pide un código de tu aplicación de autenticación.
totp-password-to-off = Tu contraseña, para desactivarlo
totp-qr-caption = Código QR con tu clave de dos pasos
totp-the-code = El código
totp-turn-off = Desactivar el inicio de sesión en dos pasos
totp-turn-on = Activar el inicio de sesión en dos pasos
totp-unavailable = Desactivado. El inicio de sesión en dos pasos todavía no está disponible en este sitio.
totp-wrong = Ese código no es correcto. Usa el código actual de tu aplicación.
your-name = Tu nombre
your-profile = Tu perfil

## Errors

no-such-page = No existe esa página.
not-found = No encontrado
server-error-text = El servidor no pudo terminar esta solicitud. Inténtalo de nuevo en un momento.
something-wrong = Algo salió mal
unavailable-retry =
    { $unit ->
        [moment] Inténtalo de nuevo en un momento.
        [seconds] Inténtalo de nuevo en unos { $n } segundos.
       *[minutes] Inténtalo de nuevo en unos { $n } minutos.
    }
unavailable-text = { $what } no está disponible ahora mismo. El resto del sitio funciona.
unavailable-title = No disponible temporalmente
unavailable-what =
    { $compartment ->
        [health] La comprobación de estado
        [sign-in] El inicio de sesión
        [forms] El envío de este formulario
        [payments] La tienda
        [search] La búsqueda
        [realtime] Las actualizaciones en directo
        [api] La API
        [editing] La edición
        [jobs] El trabajo en segundo plano
        [mail] El envío de correo
        [webhooks] Los webhooks
        [sharing] Los canales y las tarjetas para redes sociales
       *[other] Esta página
    }

## Mail

mail-copy-link = O copia esta dirección en tu navegador: { $link }
mail-decision-approved-text = { $who } aprobó y publicó { $kind } { $title }.
mail-decision-back-text = { $who } devolvió { $kind } { $title } para cambios.
mail-decision-changes = Se piden cambios
mail-decision-note = Nota: { $note }
mail-decision-published = Publicado
mail-hello = Hola:
mail-hello-name = Hola, { $name }:
mail-ignore = Si no lo pediste tú, ignora este mensaje.
mail-link-once = El enlace funciona una vez y caduca en { $minutes } minutos.
mail-link-once-hours = El enlace funciona una vez y caduca en { $hours } horas
mail-notify-subject = Nuevo { $form } n.º { $id }
mail-notify-text = Llegó un nuevo { $form } a { $site } el { $at } (n.º { $id }).
mail-open-in-admin = Abrirlo en la administración
mail-preview = Vista previa
mail-receipt-keep = Guarda este mensaje como comprobante.
mail-receipt-reference = Referencia: n.º { $id }
mail-receipt-subject = Hemos recibido tu { $form } (n.º { $id })
mail-receipt-text = gracias. Este es tu comprobante del { $form } que enviaste a { $site } el { $at }.
mail-receipt-title = Comprobante n.º { $id }
mail-receipt-what = Lo que enviaste
mail-received-at = Recibido el { $at }.
mail-reset-ignore = Si no lo pediste tú, ignora este mensaje: tu contraseña no cambia.
mail-reset-link-intro = Abre este enlace para elegir una contraseña nueva. Funciona una vez y caduca en { $minutes } minutos:
mail-reset-subject = Restablece tu contraseña de { $site }
mail-reset-text = alguien (esperamos que tú) pidió restablecer la contraseña de tu cuenta en { $site }.
mail-review-in-admin = Revisarlo en la administración
mail-review-note = Su nota: { $note }
mail-review-subject = Revisión solicitada: { $title }
mail-review-text = { $who } te pide que revises { $kind } { $title } antes de publicarlo.
mail-review-title = Revisión solicitada
mail-see-in-admin = Verlo en la administración
mail-sent-by = Enviado por { $site }
mail-verify-button = Confirmar mi dirección
mail-verify-subject = Confirma tu correo electrónico en { $site }
mail-verify-text = confirma este correo electrónico para iniciar sesión en { $site }.
mail-verify-title = Confirma tu correo electrónico
mail-welcome-confirm = confirma este correo electrónico para terminar de crear tu cuenta en { $site }.
mail-welcome-ignore = Si no la creaste tú, ignora este mensaje.
mail-welcome-ignore-remove = Si no la creaste tú, ignora este mensaje o respóndelo y la eliminaremos.
mail-welcome-ready = tu cuenta en { $site } está lista. Inicia sesión en { $url } con este correo electrónico.
mail-welcome-ready-html = tu cuenta en { $site } está lista.
mail-welcome-reply-remove = Si no la creaste tú, responde a este mensaje y la eliminaremos.
mail-welcome-subject = Te damos la bienvenida a { $site }
mail-welcome-title = Bienvenida
mail-welcome-with-address = con este correo electrónico.

## Admin (the screens used most; the rest falls back to English)

admin-accounts = Cuentas
admin-action = Acción
admin-actions = Acciones
admin-add-a-block = Añadir un bloque
admin-add-block = Añadir bloque
admin-admin = administración
admin-any = Cualquiera
admin-anyone = Cualquier persona
admin-api-tokens = Tokens de la API
admin-app-models = Modelos de la aplicación
admin-apply-to-the-selected-items = Aplicar a los elementos seleccionados
admin-approve-and-publish = Aprobar y publicar
admin-audit-log = Registro de cambios
admin-cancel = Cancelar
admin-clear-the-filter = Quitar el filtro
admin-conflict = { $who } guardó este elemento ({ $type }) mientras lo editabas.
admin-conflict-same = Tu versión y la versión actual tienen los mismos valores.
admin-conflict-same-status = Tu versión y la versión actual tienen los mismos valores, pero distinto estado.
admin-conflict-versions = Empezaste desde la versión { $expected }; ahora es la versión { $current }. No se sobrescribió nada y tus cambios siguen en el formulario de abajo.
admin-content = Contenido
admin-control-room = Sala de control
admin-created-by = Creado por
admin-current-version = Versión actual
admin-delete = Eliminar
admin-delete-history-kept = Su historial se conserva.
admin-delete-page-removed = Su página { $url } se quita del sitio.
admin-delete-question = ¿Eliminar { $type } { $title } (versión { $version }, { $status })?
admin-draft = Borrador
admin-draft-not-on-site = Borrador: no está en el sitio.
admin-draft-not-on-the-site = Borrador (no está en el sitio)
admin-draft-send = Borrador: no está en el sitio. Cuando esté listo, envíalo a revisión; lo mirará alguien que pueda publicarlo.
admin-drafts = Borradores
admin-edit = Editar
admin-export-as-csv = Exportar como CSV
admin-field = Campo
admin-forms = Formularios
admin-history = Historial
admin-import-from-csv = Importar desde CSV
admin-jobs = Tareas
admin-list-caption =
    { $count ->
        [one] { $count } elemento ({ $type }), página { $page } de { $pages }
       *[other] { $count } elementos ({ $type }), página { $page } de { $pages }
    }
admin-media = Medios
admin-move-down = Bajar
admin-move-up = Subir
admin-new-item = Nuevo: { $type }
admin-next-page = Página siguiente
admin-no-blocks-yet = Todavía no hay bloques.
admin-no-items = No hay elementos.
admin-no-items-match = Ningún elemento coincide.
admin-none = (ninguno)
admin-not-published = no publicado
admin-not-saved-because = No se guardó: { $why }.
admin-not-saved-fields = No se guardó: corrige los campos marcados abajo.
admin-notice-approved = Aprobado y publicado.
admin-notice-created = Creado.
admin-notice-deleted = Eliminado.
admin-notice-restored = Restaurado. Ahora es la versión actual.
admin-notice-saved = Guardado. Las páginas publicadas se reescriben en un momento.
admin-notice-submitted = Enviado a revisión. Se avisó a los revisores.
admin-notice-returned = Devuelto para cambios. Se avisó al autor.
admin-notice-withdrawn = Se retiró la solicitud de revisión.
admin-on-the-site = En el sitio
admin-orders = Pedidos
admin-preview = Vista previa con el diseño del sitio
admin-preview-draft = Vista previa del borrador con el diseño del sitio
admin-previous-page = Página anterior
admin-publish = Publicar
admin-published = Publicado.
admin-publishing = Publicación
admin-read-only = (solo lectura)
admin-read-only-type = Tus roles te permiten leer este elemento ({ $type }), pero no cambiarlo.
admin-redirects = Redirecciones
admin-review = Revisión
admin-role-confirm = Confirma con una segunda credencial
admin-role-confirm-code = O escribe uno de tus códigos de recuperación (se gasta)
admin-role-confirm-code-button = Confirmar con el código
admin-role-confirm-host = Con un código del intérprete de órdenes del servidor
admin-role-confirm-host-button = Confirmar con el código del servidor
admin-role-confirm-host-code = Código del intérprete de órdenes del servidor
admin-role-confirm-host-intro = En la carpeta del sitio en el servidor, ejecuta la orden de abajo. Muestra un código que confirma solo este cambio, una vez, en un plazo de { $minutes } minutos. Se avisa a todos los administradores.
admin-role-confirm-intro = Eres el único administrador que puede aprobar esto. Confírmalo con una credencial distinta de la que acabas de usar: otra llave de acceso o, después de una llave de acceso, uno de tus códigos de recuperación o un código del intérprete de órdenes del servidor.
admin-role-confirm-passkey = Usar otra llave de acceso
admin-roles = Roles
admin-save = Guardar
admin-save-my-version = Guardar mi versión
admin-search-titles = Buscar en los títulos
admin-select = Seleccionar
admin-send-for-review = Enviar a revisión
admin-sent-by-who = , enviado por { $who }
admin-separate-terms-with-commas = Separa los términos con comas.
admin-signed-in-as = Sesión iniciada como { $name } ({ $email }).
admin-signed-in-roles = Sesión iniciada como { $name } ({ $email }), roles: { $roles }.
admin-slug = Slug
admin-slug-empty = Déjalo vacío para crearlo a partir del título.
admin-slug-help = Parte de la dirección de la página.
admin-slug-moves = Cambiarlo mueve la página.
admin-someone = Alguien
admin-taxonomy = Taxonomía
admin-title = Título
admin-type = Tipo
admin-unpublish = Despublicar
admin-updated = Actualizado
admin-upload-busy = El servidor no puede recibir el archivo ahora. Se volverá a intentar en breve.
admin-upload-cancel = Cancelar
admin-upload-cancelled = Subida cancelada.
admin-upload-continue = Continuar
admin-upload-detail = { $percent } %: { $sent } de { $total } enviados
admin-upload-expired = La parte que ya se había enviado ya no está: las subidas sin terminar se guardan 24 horas. Pulsa Continuar para enviar el archivo desde el principio.
admin-upload-failed = La subida no ha funcionado. Pulsa Continuar para intentarlo de nuevo. Lo enviado hasta ahora se conserva.
admin-upload-finishing = Todo enviado. El servidor está comprobando el archivo.
admin-upload-full = El servidor no tiene espacio para este archivo ahora. Avisa a la persona que gestiona el sitio. Lo enviado hasta ahora se guarda 24 horas: pulsa Continuar para intentarlo de nuevo.
admin-upload-large = Este archivo es demasiado grande. El límite es { $max } MB.
admin-upload-lost = Se ha perdido la conexión. Se volverá a intentar en breve.
admin-upload-many = Hay demasiadas subidas sin terminar. Inténtalo de nuevo dentro de una hora.
admin-upload-offline = Sigue sin haber conexión. Lo enviado hasta ahora se guarda 24 horas. Pulsa Continuar cuando vuelvas a tener conexión.
admin-upload-original = Enviar el original
admin-upload-original-help = Si no, las fotos grandes se reducen primero en este dispositivo, lo que ahorra tiempo y datos.
admin-upload-pause = Pausar
admin-upload-paused = En pausa. Lo enviado hasta ahora se guarda 24 horas.
admin-upload-progress = Progreso de la subida
admin-upload-refused = El servidor ha rechazado este archivo. Debe ser un JPEG, PNG, GIF, WebP o PDF que no esté dañado, y una imagen puede tener como máximo { $max } millones de píxeles.
admin-upload-sending = Subiendo.
admin-upload-sending-percent = Subiendo: { $percent } %.
admin-upload-session = Tu sesión ha terminado. Vuelve a iniciar sesión y elige el mismo archivo para continuar.
admin-upload-shrinking = Reduciendo la foto.
admin-upload-signin = Volver a iniciar sesión
admin-upload-smaller = Foto reducida: { $after } en lugar de { $before }.
admin-upload-unreadable = No se ha podido leer este archivo. Vuelve a elegirlo.
admin-upload-waiting = Hay una subida sin terminar: ha llegado el { $percent } %. Vuelve a elegir el mismo archivo para continuar. Otro archivo empieza una subida nueva.
admin-version = Versión
admin-version-status = Versión { $version }, { $status }, actualizado
admin-view-on-the-site = Ver en el sitio
admin-view-site = Ver el sitio
admin-waiting-for-review = Esperando revisión
admin-webhooks = Webhooks
admin-your-changes-were-not-saved = Tus cambios no se guardaron
admin-your-roles-cannot-publish-or = (tus roles no pueden publicar ni despublicar)
admin-your-roles-do-not-show-any-content = Tus roles no muestran ningún tipo de contenido.
admin-your-version = Tu versión
items = Elementos
remove = Quitar
status = Estado
status-draft = borrador
status-published = publicado

# The Site maintenance page (D039).
admin-maintenance = Mantenimiento del sitio
admin-maintenance-intro = Estas acciones mantienen el sitio en buen estado. Cada una se ejecuta en segundo plano con prioridad baja, no puede dejar el sitio fuera de servicio y queda registrada en el registro de cambios.
admin-maintenance-rerender-all = Volver a generar todas las páginas
admin-maintenance-rerender-all-hint = Genera de nuevo cada página publicada a partir del contenido y la escribe.
admin-maintenance-rerender-tags = Volver a generar páginas por etiqueta
admin-maintenance-rerender-tags-hint = Genera de nuevo solo las páginas cuyo último renderizado registró alguna de estas etiquetas de caché.
admin-maintenance-tags = Etiquetas de caché, separadas por espacios (por ejemplo c:article)
admin-maintenance-repair = Comprobar y reparar los archivos publicados
admin-maintenance-repair-hint = Compara cada archivo publicado con lo que se registró al publicarlo y vuelve a escribir los que faltan o están dañados.
admin-maintenance-reindex = Reconstruir los índices de búsqueda y de etiquetas
admin-maintenance-reindex-hint = Reconstruye a partir del contenido el índice de búsqueda y el registro de qué etiquetas lleva cada página. Solo se escriben las páginas que difieren.
admin-maintenance-clear-caches = Vaciar las cachés de renderizado
admin-maintenance-clear-caches-hint = Descarta las partes de páginas guardadas en memoria para que se generen de nuevo. Los archivos publicados y la CDN no se tocan.
admin-maintenance-run = Ejecutar
admin-maintenance-continue = Continuar
admin-maintenance-heavy = Pide que confirmes con tu llave de acceso.
admin-maintenance-start = Empezar
admin-maintenance-confirm-hint = En un sitio grande puede tardar un rato. Mientras tanto, el sitio sigue sirviendo sus páginas.
admin-maintenance-last = Última vez en cola { $at } por { $who }: { $status }
admin-maintenance-status-queued = en espera
admin-maintenance-status-running = en curso
admin-maintenance-status-done = hecho
admin-maintenance-status-dead = fallido
admin-maintenance-status-gone = terminado
admin-maintenance-queued = En cola. Se ejecuta en segundo plano; esta página muestra cuándo termina.
admin-maintenance-refused-busy = ya está en cola o en curso, así que no se puso nada más en cola.
admin-maintenance-refused-cooling = se ejecutó hace poco. Puedes volver a ejecutarla dentro de { $minutes } min.
admin-maintenance-refused-shedding = El servidor está muy cargado: el mantenimiento está en pausa y no se puso nada en cola. Inténtalo más tarde.
admin-maintenance-refused-storage = Al servidor casi no le queda espacio de almacenamiento: el mantenimiento está en pausa y no se puso nada en cola. El administrador del alojamiento puede liberar espacio.
admin-maintenance-refused-tags = escribe de 1 a 20 etiquetas de caché, como c:article o i:article:3.
admin-maintenance-retry-dead = Reintentar las tareas en segundo plano fallidas
admin-maintenance-retry-dead-hint = Las tareas que fallaron en todos los intentos, como un correo o la entrega de un webhook, se pueden poner de nuevo en cola, todas las de un mismo tipo a la vez.
admin-maintenance-no-dead = Ninguna tarea en segundo plano ha fallado.
admin-maintenance-dead-count = Fallidas: { $n }
admin-maintenance-retry-kind = Reintentar todas ({ $kind }): { $n }
admin-maintenance-kind-webhook = Entregas de webhooks
admin-maintenance-dead-changed = Las tareas fallidas de este tipo cambiaron desde que abriste esta página. Revisa el nuevo número y vuelve a confirmar.
admin-maintenance-cdn-purge = Purgar la CDN por etiqueta
admin-maintenance-cdn-purge-hint = Pide a la CDN que descarte sus copias de las páginas que llevan alguna de estas etiquetas de caché, para que los visitantes reciban copias nuevas. Los archivos publicados no se tocan.
admin-maintenance-last-ok = La última ejecución correcta terminó { $at }:
admin-maintenance-did-checked = Archivos comprobados: { $n }
admin-maintenance-did-repaired = Archivos reparados: { $n }
admin-maintenance-did-unknown = Archivos que este almacenamiento no pudo volver a leer: { $n }
admin-maintenance-did-rendered = Páginas generadas de nuevo: { $n }
admin-maintenance-did-deleted = Páginas quitadas: { $n }
admin-maintenance-did-indexed = Documentos indexados para la búsqueda: { $n }
admin-maintenance-did-retried = Tareas puestas de nuevo en cola: { $n }
admin-maintenance-did-purged = Etiquetas purgadas: { $n }

## Translation status (/admin/translations/)
admin-translations = Traducciones
admin-tr-forbidden = ver el estado de las traducciones: hace falta un sitio en más de un idioma y el permiso para ver un tipo traducible
admin-tr-intro = Cada cifra es el número de elementos en { $source } en ese estado en el idioma. Elija una para verlos.
admin-tr-by-language = Por idioma
admin-tr-list = Elementos y sus traducciones
admin-tr-language = Idioma
admin-tr-all-languages = Todos los idiomas
admin-tr-type = Tipo de contenido
admin-tr-state = Estado
admin-tr-all-states = Todos los estados
admin-tr-filter = Mostrar
admin-tr-open = Abrir las traducciones de { $title }
admin-tr-edit-translation = Editar la traducción
admin-tr-pages = Páginas de la lista
admin-tr-newer = Más recientes
admin-tr-older = Más antiguos
admin-tr-none = Ningún elemento coincide.
admin-tr-state-missing = sin traducir
admin-tr-state-draft = borrador
admin-tr-state-out-of-date = desactualizada
admin-tr-state-up-to-date = al día

## Second factors and sessions per role

second-factor-title = Un paso más: un segundo factor
second-factor-intro = Tu rol necesita más de una forma de demostrar que eres tú. Añade una llave de acceso para continuar. Aún no has iniciado sesión.
second-factor-prove = Tu rol necesita un segundo factor. Usa tu llave de acceso para continuar. Aún no has iniciado sesión.
second-factor-add-passkey = Añadir una llave de acceso
second-factor-totp = O usa un código de una aplicación de autenticación, junto con tu contraseña
sessions-title = Dónde has iniciado sesión
sessions-intro = Si no reconoces alguna, ciérrala y cambia tu forma de iniciar sesión.
sessions-this-one = Este navegador
sessions-other = Otra sesión
sessions-unknown-browser = Navegador desconocido
sessions-address = Dirección { $ip }
sessions-times = Desde { $from }, último uso { $seen }
sessions-end = Cerrar esta sesión
sessions-end-one = Cerrar la sesión de { $from }
sessions-end-others = Cerrar todas las demás
sessions-end-all = Cerrar todas las sesiones
sessions-ended = La sesión se ha cerrado.
sessions-others-ended = Todas tus demás sesiones se han cerrado.
sessions-none = Sin sesiones abiertas.
admin-notice-sessions-ended = Las sesiones se han cerrado.
admin-role-policy = Reglas de inicio de sesión de cada rol
admin-role-policy-hint = Qué necesita cada rol para iniciar sesión y cuánto duran sus sesiones. Una cuenta sin rol sigue las reglas de los miembros.
admin-role-policy-for = Reglas de inicio de sesión: { $role }
admin-role-policy-passkey = Para guardar hace falta haber usado tu llave de acceso en los últimos minutos.
admin-role-policy-confirm = Usa primero tu llave de acceso
admin-role-policy-privileged = Siempre necesita una llave de acceso.
admin-role-policy-missing = Cuentas que aún no tienen segundo factor: { $missing } de { $accounts }.
admin-role-policy-second-factor = Exigir un segundo factor
admin-role-policy-second-factor-hint = Una llave de acceso, o una contraseña con un código de una aplicación de autenticación si este sitio permite contraseñas. Los códigos enviados por correo y las comprobaciones de un proveedor de inicio de sesión no cuentan. Las cuentas que no lo tengan lo añadirán en su próxima petición.
admin-role-policy-session = Duración máxima de la sesión, en minutos
admin-role-policy-idle = Tiempo máximo sin actividad, en minutos
admin-role-policy-max = Máximo de sesiones a la vez
admin-role-policy-empty-any = Déjalo vacío para no poner límite. Si se supera, se cierra la sesión más antigua.
admin-role-policy-empty-host = Déjalo vacío para usar el límite del servidor, { $max }.
admin-role-policy-at-once = Una regla más estricta también se aplica a quienes ya han iniciado sesión, en su próxima petición.
admin-role-policy-on = Segundo factor obligatorio.
admin-role-policy-off = Segundo factor no obligatorio.
admin-security-policy-saved = Las reglas se han guardado. El cambio está en el registro de auditoría.
admin-no-account-with-address = Ninguna cuenta tiene esa dirección. Escribe la dirección completa.
