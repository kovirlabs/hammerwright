### Texto do Hammerwright em português (do Brasil).
### MACHINE-DRAFTED FIRST PASS: drafted by a machine and not yet reviewed
### by a fluent speaker. Review it before relying on it (DECISIONS.md,
### "Internationalisation"; docs: "Languages").
### Covers the visitors' pages, account pages, mail, errors and the
### admin's main screens; anything missing is shown in English and listed
### by `engine doctor`. Portuguese plural categories: one (0 and 1) and
### other.

-brand = Hammerwright

## Site pages

all = Todos
breadcrumb = Trilha de navegação
browse = Navegar
built-with = Feito com
chart = Gráfico
clear = Limpar
close = Fechar
data = Dados
filter = Filtrar
filter-by = Filtrar por { $vocabulary }
form-back = Voltar
form-choose = Escolha…
form-required = (obrigatório)
form-step-done = (concluído)
form-steps = Etapas
gallery = Galeria
get-started = Começar
home-latest = Mais recentes
label = Rótulo
leave-empty = Deixe este campo vazio
menu = Menu
nav-main = Principal
next = Próximo
not-found-home = Ir para a página inicial
not-found-text = Não há página neste endereço. Ela pode ter sido movida, ou o link pode estar digitado errado.
not-found-title = Página não encontrada
nothing-to-show = Nada para mostrar.
nothing-yet = Ainda não há nada aqui.
on-this-page = Nesta página
open = Abrir
open-as-page = (abrir como página)
page-of = Página { $page } de { $pages }
pagination = Paginação
pagination-newer = ← Mais recentes
pagination-older = Mais antigos →
previous = Anterior
previous-and-next = Anterior e próximo
related = Relacionados
search = Pesquisar
search-more = Mais resultados
search-needs-js = A pesquisa neste site precisa de JavaScript.
search-pages = Páginas de resultados
search-previous = Resultados anteriores
search-results =
    { $count ->
        [0] Nenhum resultado para “{ $query }”
        [one] { $count } resultado para “{ $query }”
       *[other] { $count } resultados para “{ $query }”
    }
search-try-other = Tente outras palavras, ou menos palavras.
skip-to-content = Pular para o conteúdo
table-none = nenhum
table-range = { $first }–{ $last } de { $total }
value = Valor

## Account pages

account-admin = Administração
account-deleted-person = conta excluída
account-profile = Perfil
ask-new-link = Pedir um novo link
back-to-sign-in = Voltar para o login
change-password = Alterar senha
change-your-password = Altere sua senha
check-email = Verifique seu e-mail
confirm-link-invalid = Este link de confirmação não é válido: já foi usado ou expirou. Entre para receber um novo.
continue = Continuar
create-account = Criar uma conta
create-account-button = Criar conta
current-password = Senha atual
email-address = Endereço de e-mail
forgot-password = Esqueceu sua senha?
form-expired = Formulário expirado
form-expired-text = Este formulário não foi aceito: falta o token de segurança, o token está desatualizado ou ele foi enviado de outro site. Volte, recarregue a página e tente de novo.
form-not-accepted = Este formulário não foi aceito.
have-account = Já tem uma conta?
link-not-valid = Link inválido
login-invalid = O endereço de e-mail ou a senha não estão corretos.
login-limited = Muitas tentativas sem sucesso. Espere 15 minutos e tente de novo, ou redefina sua senha.
mail-reset-button = Escolher uma nova senha
name = Nome
new-password = Nova senha
new-password-again = Nova senha de novo
notice-logout = Você saiu.
notice-name = Seu nome foi salvo.
notice-oidc-already = Esse login já estava vinculado à sua conta.
notice-oidc-last = Não desvinculado: sua conta não tem senha, então esta é sua única forma de entrar. Defina uma senha primeiro (use “Esqueceu sua senha?” na página de login).
notice-oidc-linked = O provedor de login foi vinculado à sua conta.
notice-oidc-unlinked = O provedor de login foi desvinculado.
notice-password = Sua senha foi alterada. Os outros dispositivos foram desconectados.
notice-preferences = Seu idioma e seu fuso horário foram salvos.
notice-reset = Sua senha foi alterada. Entre com a nova.
notice-totp-off = O login em duas etapas está desativado.
notice-totp-on = O login em duas etapas está ativado.
notice-verified = Seu endereço de e-mail foi confirmado. Entre para continuar.
or-sign-in-with = Ou entre com
password = Senha
password-help-words = Pelo menos 12 caracteres. Algumas palavras sem relação entre si formam uma boa senha.
password-length-help = Pelo menos 12 caracteres.
profile-language = Idioma
profile-language-heading = Idioma e fuso horário
profile-language-help = O idioma destas páginas e dos e-mails que o site envia para você, e o fuso horário em que os horários são mostrados.
profile-save-language = Salvar idioma e fuso horário
profile-site-default = O padrão do site
profile-this = Este campo
profile-time-zone = Fuso horário
profile-time-zone-help = Um nome de fuso horário como America/Sao_Paulo ou Europe/Lisbon; vazio para o do site.
profile-time-zone-unknown = Não existe fuso horário com esse nome.
register-limited = Muitas contas foram criadas a partir da sua rede recentemente. Tente mais tarde.
reset-link-invalid = Este link de redefinição de senha é inválido, já foi usado ou expirou.
reset-sent = Se existir uma conta com esse endereço, um link para escolher uma nova senha está a caminho. Ele funciona uma vez, por uma hora.
reset-your-password = Redefinir sua senha
save-name = Salvar nome
send-reset-link = Enviar link de redefinição
set-password = Definir senha
sign-in = Entrar
sign-in-with = Entrar com { $provider }
sign-out = Sair
sso-heading = Provedores de login
sso-last = Sua conta não tem senha: mantenha pelo menos um provedor vinculado, ou defina uma senha com “Esqueceu sua senha?” na página de login.
sso-link = Vincular { $provider }
sso-linked = vinculado
sso-no-longer-offered = este site não oferece mais
sso-not-linked = não vinculado.
sso-text = Entre com outra conta que você tem, sem a sua senha daqui.
sso-unlink = Desvincular { $provider }
this-password = Esta senha
totp-code = Código do aplicativo
totp-code-app = Código do seu aplicativo autenticador
totp-heading = Login em duas etapas
totp-key = Chave:
totp-limited = Muitas tentativas sem sucesso. Espere 15 minutos e entre de novo.
totp-off-text = Desativado. Para ativar, escaneie este código com um aplicativo autenticador (ou adicione a chave à mão, baseada em tempo) e digite o código que ele mostrar.
totp-on-text = Ativado. Para entrar, é pedido um código do seu aplicativo autenticador.
totp-password-to-off = Sua senha, para desativar
totp-qr-caption = Código QR com sua chave de login em duas etapas
totp-the-code = O código
totp-turn-off = Desativar o login em duas etapas
totp-turn-on = Ativar o login em duas etapas
totp-unavailable = Desativado. O login em duas etapas ainda não está disponível neste site.
totp-wrong = Esse código não está correto. Use o código atual do seu aplicativo.
your-name = Seu nome
your-profile = Seu perfil

## Errors

no-such-page = Essa página não existe.
not-found = Não encontrado
server-error-text = O servidor não conseguiu concluir esta solicitação. Tente de novo em instantes.
something-wrong = Algo deu errado
unavailable-retry =
    { $unit ->
        [moment] Tente de novo em instantes.
        [seconds] Tente de novo em cerca de { $n } segundos.
       *[minutes] Tente de novo em cerca de { $n } minutos.
    }
unavailable-text = { $what } não está disponível agora. O resto do site está funcionando.
unavailable-title = Temporariamente indisponível
unavailable-what =
    { $compartment ->
        [health] A verificação de saúde
        [sign-in] O login
        [forms] O envio deste formulário
        [payments] A loja
        [search] A pesquisa
        [realtime] As atualizações ao vivo
        [api] A API
        [editing] A edição
        [jobs] O trabalho em segundo plano
        [mail] O envio de e-mails
        [webhooks] Os webhooks
        [sharing] Os feeds e os cartões de compartilhamento
       *[other] Esta página
    }

## Mail

mail-copy-link = Ou copie este endereço no seu navegador: { $link }
mail-decision-approved-text = { $who } aprovou e publicou { $kind } { $title }.
mail-decision-back-text = { $who } devolveu { $kind } { $title } para alterações.
mail-decision-changes = Alterações pedidas
mail-decision-note = Observação: { $note }
mail-decision-published = Publicado
mail-hello = Olá,
mail-hello-name = Olá, { $name },
mail-ignore = Se não foi você quem pediu, ignore esta mensagem.
mail-link-once = O link funciona uma vez e expira em { $minutes } minutos.
mail-link-once-hours = O link funciona uma vez e expira em { $hours } horas
mail-notify-subject = Novo { $form } nº { $id }
mail-notify-text = Um novo { $form } chegou em { $site } em { $at } (nº { $id }).
mail-open-in-admin = Abrir na administração
mail-preview = Prévia
mail-receipt-keep = Guarde esta mensagem para seus registros.
mail-receipt-reference = Referência: nº { $id }
mail-receipt-subject = Recebemos seu { $form } (nº { $id })
mail-receipt-text = obrigado. Este é o seu comprovante do { $form } que você enviou para { $site } em { $at }.
mail-receipt-title = Comprovante nº { $id }
mail-receipt-what = O que você enviou
mail-received-at = Recebido em { $at }.
mail-reset-ignore = Se não foi você quem pediu, ignore esta mensagem: sua senha continua a mesma.
mail-reset-link-intro = Abra este link para escolher uma nova senha. Ele funciona uma vez e expira em { $minutes } minutos:
mail-reset-subject = Redefina sua senha em { $site }
mail-reset-text = alguém (esperamos que você) pediu para redefinir a senha da sua conta em { $site }.
mail-review-in-admin = Revisar na administração
mail-review-note = Observação: { $note }
mail-review-subject = Revisão pedida: { $title }
mail-review-text = { $who } pede que você revise { $kind } { $title } antes da publicação.
mail-review-title = Revisão pedida
mail-see-in-admin = Ver na administração
mail-sent-by = Enviado por { $site }
mail-verify-button = Confirmar meu endereço
mail-verify-subject = Confirme seu endereço de e-mail em { $site }
mail-verify-text = confirme este endereço de e-mail para entrar em { $site }.
mail-verify-title = Confirme seu endereço de e-mail
mail-welcome-confirm = confirme este endereço de e-mail para terminar de criar sua conta em { $site }.
mail-welcome-ignore = Se não foi você quem criou, ignore esta mensagem.
mail-welcome-ignore-remove = Se não foi você quem criou, ignore esta mensagem ou responda e nós a removeremos.
mail-welcome-ready = sua conta em { $site } está pronta. Entre em { $url } com este endereço de e-mail.
mail-welcome-ready-html = sua conta em { $site } está pronta.
mail-welcome-reply-remove = Se não foi você quem criou, responda a esta mensagem e nós a removeremos.
mail-welcome-subject = Boas-vindas a { $site }
mail-welcome-title = Boas-vindas
mail-welcome-with-address = com este endereço de e-mail.

## Admin (the screens used most; the rest falls back to English)

admin-accounts = Contas
admin-action = Ação
admin-actions = Ações
admin-add-a-block = Adicionar um bloco
admin-add-block = Adicionar bloco
admin-admin = administração
admin-any = Qualquer
admin-anyone = Qualquer pessoa
admin-api-tokens = Tokens da API
admin-app-models = Modelos do aplicativo
admin-apply-to-the-selected-items = Aplicar aos itens selecionados
admin-approve-and-publish = Aprovar e publicar
admin-audit-log = Registro de alterações
admin-cancel = Cancelar
admin-clear-the-filter = Limpar o filtro
admin-conflict = { $who } salvou este item ({ $type }) enquanto você o editava.
admin-conflict-same = Sua versão e a versão atual têm os mesmos valores.
admin-conflict-same-status = Sua versão e a versão atual têm os mesmos valores, mas status diferentes.
admin-conflict-versions = Você começou da versão { $expected }; agora é a versão { $current }. Nada foi sobrescrito, e suas alterações continuam no formulário abaixo.
admin-content = Conteúdo
admin-control-room = Sala de controle
admin-created-by = Criado por
admin-current-version = Versão atual
admin-delete = Excluir
admin-delete-history-kept = O histórico é mantido.
admin-delete-page-removed = A página { $url } sai do site.
admin-delete-question = Excluir { $type } { $title } (versão { $version }, { $status })?
admin-draft = Rascunho
admin-draft-not-on-site = Rascunho: não está no site.
admin-draft-not-on-the-site = Rascunho (não está no site)
admin-draft-send = Rascunho: não está no site. Quando estiver pronto, envie para revisão; alguém que pode publicá-lo vai olhar.
admin-drafts = Rascunhos
admin-edit = Editar
admin-export-as-csv = Exportar como CSV
admin-field = Campo
admin-forms = Formulários
admin-history = Histórico
admin-import-from-csv = Importar de CSV
admin-jobs = Tarefas
admin-list-caption =
    { $count ->
        [one] { $count } item ({ $type }), página { $page } de { $pages }
       *[other] { $count } itens ({ $type }), página { $page } de { $pages }
    }
admin-media = Mídia
admin-move-down = Mover para baixo
admin-move-up = Mover para cima
admin-new-item = Novo: { $type }
admin-next-page = Próxima página
admin-no-blocks-yet = Ainda não há blocos.
admin-no-items = Nenhum item.
admin-no-items-match = Nenhum item corresponde.
admin-none = (nenhum)
admin-not-published = não publicado
admin-not-saved-because = Não salvo: { $why }.
admin-not-saved-fields = Não salvo: corrija os campos marcados abaixo.
admin-notice-approved = Aprovado e publicado.
admin-notice-created = Criado.
admin-notice-deleted = Excluído.
admin-notice-restored = Restaurado. Esta é agora a versão atual.
admin-notice-saved = Salvo. As páginas publicadas são reescritas em instantes.
admin-notice-submitted = Enviado para revisão. Os revisores foram avisados.
admin-notice-returned = Devolvido para alterações. O autor foi avisado.
admin-notice-withdrawn = Pedido de revisão retirado.
admin-on-the-site = No site
admin-orders = Pedidos
admin-preview = Prévia no layout do site
admin-preview-draft = Prévia do rascunho no layout do site
admin-previous-page = Página anterior
admin-publish = Publicar
admin-published = Publicado.
admin-publishing = Publicação
admin-read-only = (somente leitura)
admin-read-only-type = Suas funções permitem ler este item ({ $type }), mas não alterá-lo.
admin-redirects = Redirecionamentos
admin-review = Revisão
admin-role-confirm = Confirme com uma segunda credencial
admin-role-confirm-code = Ou digite um dos seus códigos de recuperação (ele é gasto)
admin-role-confirm-code-button = Confirmar com o código
admin-role-confirm-host = Com um código do terminal do servidor
admin-role-confirm-host-button = Confirmar com o código do servidor
admin-role-confirm-host-code = Código do terminal do servidor
admin-role-confirm-host-intro = Na pasta do site no servidor, execute o comando abaixo. Ele mostra um código que confirma apenas esta mudança, uma vez, dentro de { $minutes } minutos. Todos os administradores são avisados.
admin-role-confirm-intro = Você é o único administrador que pode aprovar isto. Confirme com uma credencial diferente da que acabou de usar: outra chave de acesso ou, depois de uma chave de acesso, um dos seus códigos de recuperação ou um código do terminal do servidor.
admin-role-confirm-passkey = Usar outra chave de acesso
admin-roles = Funções
admin-save = Salvar
admin-save-my-version = Salvar minha versão
admin-search-titles = Pesquisar nos títulos
admin-select = Selecionar
admin-send-for-review = Enviar para revisão
admin-sent-by-who = , enviado por { $who }
admin-separate-terms-with-commas = Separe os termos com vírgulas.
admin-signed-in-as = Conectado como { $name } ({ $email }).
admin-signed-in-roles = Conectado como { $name } ({ $email }), funções: { $roles }.
admin-slug = Slug
admin-slug-empty = Deixe vazio para criar a partir do título.
admin-slug-help = Parte do endereço da página.
admin-slug-moves = Alterá-lo move a página.
admin-someone = Alguém
admin-taxonomy = Taxonomia
admin-title = Título
admin-type = Tipo
admin-unpublish = Despublicar
admin-updated = Atualizado
admin-upload-busy = O servidor não pode receber o arquivo agora. Tentando de novo em breve.
admin-upload-cancel = Cancelar
admin-upload-cancelled = Envio cancelado.
admin-upload-continue = Continuar
admin-upload-detail = { $percent }%: { $sent } de { $total } enviados
admin-upload-expired = A parte que já tinha sido enviada não existe mais: envios inacabados são guardados por 24 horas. Toque em Continuar para enviar o arquivo desde o início.
admin-upload-failed = O envio não deu certo. Toque em Continuar para tentar de novo. O que já foi enviado é mantido.
admin-upload-finishing = Tudo enviado. O servidor está verificando o arquivo.
admin-upload-full = O servidor não tem espaço para este arquivo agora. Avise a pessoa que administra o site. O que já foi enviado é guardado por 24 horas: toque em Continuar para tentar de novo.
admin-upload-large = Este arquivo é grande demais. O limite é { $max } MB.
admin-upload-lost = A conexão caiu. Tentando de novo em breve.
admin-upload-many = Há envios inacabados demais. Tente de novo daqui a uma hora.
admin-upload-offline = Ainda sem conexão. O que já foi enviado é guardado por 24 horas. Toque em Continuar quando estiver on-line de novo.
admin-upload-original = Enviar o original
admin-upload-original-help = Caso contrário, fotos grandes são reduzidas primeiro neste aparelho, o que economiza tempo e dados.
admin-upload-pause = Pausar
admin-upload-paused = Em pausa. O que já foi enviado é guardado por 24 horas.
admin-upload-progress = Progresso do envio
admin-upload-refused = O servidor recusou este arquivo. Ele deve ser um JPEG, PNG, GIF, WebP ou PDF sem danos, e uma imagem pode ter no máximo { $max } milhões de pixels.
admin-upload-sending = Enviando.
admin-upload-sending-percent = Enviando: { $percent }%.
admin-upload-session = Sua sessão terminou. Entre de novo e escolha o mesmo arquivo para continuar.
admin-upload-shrinking = Reduzindo a foto.
admin-upload-signin = Entrar de novo
admin-upload-smaller = Foto reduzida: { $after } em vez de { $before }.
admin-upload-unreadable = Não foi possível ler este arquivo. Escolha-o de novo.
admin-upload-waiting = Há um envio não terminado: { $percent }% já chegou. Escolha o mesmo arquivo de novo para continuar. Outro arquivo começa um novo envio.
admin-version = Versão
admin-version-status = Versão { $version }, { $status }, atualizado
admin-view-on-the-site = Ver no site
admin-view-site = Ver o site
admin-waiting-for-review = Aguardando revisão
admin-webhooks = Webhooks
admin-your-changes-were-not-saved = Suas alterações não foram salvas
admin-your-roles-cannot-publish-or = (suas funções não podem publicar nem despublicar)
admin-your-roles-do-not-show-any-content = Suas funções não mostram nenhum tipo de conteúdo.
admin-your-version = Sua versão
items = Itens
remove = Remover
status = Status
status-draft = rascunho
status-published = publicado

# The Site maintenance page (D039).
admin-maintenance = Manutenção do site
admin-maintenance-intro = Estas ações mantêm o site em bom estado. Cada uma corre em segundo plano com baixa prioridade, não pode deixar o site fora do ar e fica registada no registo de alterações.
admin-maintenance-rerender-all = Gerar de novo todas as páginas
admin-maintenance-rerender-all-hint = Gera de novo cada página publicada a partir do conteúdo e escreve-a.
admin-maintenance-rerender-tags = Gerar de novo páginas por etiqueta
admin-maintenance-rerender-tags-hint = Gera de novo apenas as páginas cuja última geração registou uma destas etiquetas de cache.
admin-maintenance-tags = Etiquetas de cache, separadas por espaços (por exemplo c:article)
admin-maintenance-repair = Verificar e reparar os ficheiros publicados
admin-maintenance-repair-hint = Compara cada ficheiro publicado com o que foi registado quando foi publicado e escreve de novo os que faltam ou estão danificados.
admin-maintenance-reindex = Reconstruir os índices de pesquisa e de etiquetas
admin-maintenance-reindex-hint = Reconstrói a partir do conteúdo o índice de pesquisa e o registo das etiquetas de cada página. Só são escritas as páginas que diferem.
admin-maintenance-clear-caches = Limpar as caches de geração
admin-maintenance-clear-caches-hint = Descarta as partes de páginas guardadas em memória, para serem geradas de novo. Os ficheiros publicados e a CDN não são tocados.
admin-maintenance-run = Executar
admin-maintenance-continue = Continuar
admin-maintenance-heavy = Pede confirmação com a sua chave de acesso.
admin-maintenance-start = Começar
admin-maintenance-confirm-hint = Num site grande pode demorar algum tempo. Entretanto, o site continua a servir as suas páginas.
admin-maintenance-last = Última vez em fila { $at } por { $who }: { $status }
admin-maintenance-status-queued = em espera
admin-maintenance-status-running = em curso
admin-maintenance-status-done = concluído
admin-maintenance-status-dead = falhou
admin-maintenance-status-gone = terminado
admin-maintenance-queued = Em fila. Corre em segundo plano; esta página mostra quando termina.
admin-maintenance-refused-busy = já está em fila ou em curso, por isso nada mais foi posto em fila.
admin-maintenance-refused-cooling = correu há pouco. Pode executá-la de novo daqui a { $minutes } min.
admin-maintenance-refused-shedding = O servidor está muito carregado: a manutenção está em pausa e nada foi posto em fila. Tente mais tarde.
admin-maintenance-refused-storage = O servidor está quase sem espaço de armazenamento: a manutenção está em pausa e nada foi posto em fila. O administrador do alojamento pode libertar espaço.
admin-maintenance-refused-tags = indique de 1 a 20 etiquetas de cache, como c:article ou i:article:3.
admin-maintenance-retry-dead = Tentar de novo as tarefas em segundo plano que falharam
admin-maintenance-retry-dead-hint = As tarefas que falharam em todas as tentativas, como um email ou a entrega de um webhook, podem voltar a ser postas em fila, todas as de um mesmo tipo de uma vez.
admin-maintenance-no-dead = Nenhuma tarefa em segundo plano falhou.
admin-maintenance-dead-count = Falharam: { $n }
admin-maintenance-retry-kind = Tentar de novo todas ({ $kind }): { $n }
admin-maintenance-kind-webhook = Entregas de webhooks
admin-maintenance-dead-changed = As tarefas falhadas deste tipo mudaram desde que abriu esta página. Verifique o novo número e confirme de novo.
admin-maintenance-cdn-purge = Purgar a CDN por etiqueta
admin-maintenance-cdn-purge-hint = Pede à CDN que descarte as suas cópias das páginas que têm uma destas etiquetas de cache, para os visitantes receberem cópias novas. Os ficheiros publicados não são tocados.
admin-maintenance-last-ok = A última execução com sucesso terminou { $at }:
admin-maintenance-did-checked = Ficheiros verificados: { $n }
admin-maintenance-did-repaired = Ficheiros reparados: { $n }
admin-maintenance-did-unknown = Ficheiros que este armazenamento não conseguiu reler: { $n }
admin-maintenance-did-rendered = Páginas geradas de novo: { $n }
admin-maintenance-did-deleted = Páginas removidas: { $n }
admin-maintenance-did-indexed = Documentos indexados para a pesquisa: { $n }
admin-maintenance-did-retried = Tarefas postas de novo em fila: { $n }
admin-maintenance-did-purged = Etiquetas purgadas: { $n }

## Translation status (/admin/translations/)
admin-translations = Traduções
admin-tr-forbidden = ver o estado das traduções: é preciso um site em mais de um idioma e permissão para ver um tipo traduzível
admin-tr-intro = Cada número é a quantidade de itens em { $source } nesse estado no idioma. Escolha um para listá-los.
admin-tr-by-language = Por idioma
admin-tr-list = Itens e as suas traduções
admin-tr-language = Idioma
admin-tr-all-languages = Todos os idiomas
admin-tr-type = Tipo de conteúdo
admin-tr-state = Estado
admin-tr-all-states = Todos os estados
admin-tr-filter = Mostrar
admin-tr-open = Abrir as traduções de { $title }
admin-tr-edit-translation = Editar a tradução
admin-tr-pages = Páginas da lista
admin-tr-newer = Mais recentes
admin-tr-older = Mais antigos
admin-tr-none = Nenhum item corresponde.
admin-tr-state-missing = em falta
admin-tr-state-draft = rascunho
admin-tr-state-out-of-date = desatualizada
admin-tr-state-up-to-date = atualizada

## Second factors and sessions per role

second-factor-title = Mais uma etapa: um segundo fator
second-factor-intro = Sua função precisa de mais de uma forma de provar que é você. Adicione uma chave de acesso para continuar. Você ainda não entrou.
second-factor-prove = Sua função precisa de um segundo fator. Use sua chave de acesso para continuar. Você ainda não entrou.
second-factor-add-passkey = Adicionar uma chave de acesso
second-factor-totp = Ou use um código de um aplicativo autenticador, junto com sua senha
sessions-title = Onde sua conta está aberta
sessions-intro = Se não reconhecer alguma sessão, encerre-a e mude sua forma de entrar.
sessions-this-one = Este navegador
sessions-other = Outra sessão
sessions-unknown-browser = Navegador desconhecido
sessions-address = Endereço { $ip }
sessions-times = Desde { $from }, último uso { $seen }
sessions-end = Encerrar esta sessão
sessions-end-one = Encerrar a sessão de { $from }
sessions-end-others = Encerrar todas as outras
sessions-end-all = Encerrar todas as sessões
sessions-ended = A sessão foi encerrada.
sessions-others-ended = Todas as suas outras sessões foram encerradas.
sessions-none = Nenhuma sessão aberta.
admin-notice-sessions-ended = As sessões foram encerradas.
admin-role-policy = Regras de login de cada função
admin-role-policy-hint = O que cada função precisa para entrar e quanto duram suas sessões. Uma conta sem função segue as regras dos membros.
admin-role-policy-for = Regras de login: { $role }
admin-role-policy-passkey = Para salvar, é preciso ter usado sua chave de acesso nos últimos minutos.
admin-role-policy-confirm = Usar primeiro sua chave de acesso
admin-role-policy-privileged = Sempre precisa de uma chave de acesso.
admin-role-policy-missing = Contas ainda sem segundo fator: { $missing } de { $accounts }.
admin-role-policy-second-factor = Exigir um segundo fator
admin-role-policy-second-factor-hint = Uma chave de acesso, ou uma senha com um código de um aplicativo autenticador se este site permitir senhas. Códigos enviados por e-mail e verificações de um provedor de login não contam. As contas que não têm um adicionam-no na próxima solicitação.
admin-role-policy-session = Duração máxima da sessão, em minutos
admin-role-policy-idle = Tempo máximo sem atividade, em minutos
admin-role-policy-max = Máximo de sessões ao mesmo tempo
admin-role-policy-empty-any = Deixe vazio para não limitar. Acima do limite, a sessão mais antiga é encerrada.
admin-role-policy-empty-host = Deixe vazio para usar o limite do servidor, { $max }.
admin-role-policy-at-once = Uma regra mais rígida também vale para quem já entrou, na próxima solicitação.
admin-role-policy-on = Segundo fator obrigatório.
admin-role-policy-off = Segundo fator não obrigatório.
admin-security-policy-saved = As regras foram salvas. A mudança está no registro de auditoria.
admin-no-account-with-address = Nenhuma conta tem esse endereço. Digite o endereço completo.
