app-name = Revolution Drive
desktop-comment = Cliente do Google Drive em desenvolvimento
desktop-description = Cliente independente do Google Drive para Linux com configuração local do OAuth. Use apenas dados de teste descartáveis.

## Shared

# Used to format sizes such as "1.5 GB".
decimal-separator = ,
account-removed = Conta { $email } desvinculada. Os arquivos locais foram mantidos.
account-added = Conta { $email } vinculada.
quota-used = { $used } de { $total } usados ({ $free } livres)
quota-used-unlimited = { $used } usados
auth-callback-success = Volte ao Revolution Drive para conferir o resultado do login. Você pode fechar esta guia.
auth-callback-failure = O login não foi concluído. Volte ao Revolution Drive e tente novamente.

# Folders created inside each account folder. Chosen once, on first use.
folder-my-drive = Meu Drive
folder-shared-drives = Drives compartilhados
sync-progress = { $done } de { $total } arquivos, { $bytes_done } de { $bytes_total }
sync-part-downloaded = { $count ->
    [one] 1 baixado ({ $bytes })
   *[other] { $count } baixados ({ $bytes })
}
sync-part-uploaded = { $count ->
    [one] 1 enviado ({ $bytes })
   *[other] { $count } enviados ({ $bytes })
}
sync-part-moved = { $count ->
    [one] 1 movido
   *[other] { $count } movidos
}
sync-part-removed = { $count ->
    [one] 1 removido deste computador
   *[other] { $count } removidos deste computador
}
sync-part-trashed = { $count ->
    [one] 1 enviado para a lixeira do Drive
   *[other] { $count } enviados para a lixeira do Drive
}
sync-part-copies = { $count ->
    [one] 1 cópia em conflito
   *[other] { $count } cópias em conflito
}
sync-part-delayed = Operações aguardando o fim do atraso de segurança: { $count }
sync-part-nothing = nada mudou
sync-conflict-copy = Alterado aqui e no Google Drive; a sua versão foi mantida como { $path }
conflict-type-clash = Mantido como está: um arquivo e uma pasta têm o mesmo nome
conflict-read-only = As suas alterações ficam neste computador: você não pode editar este arquivo no Google Drive
conflict-local-version = Não foi possível verificar a cópia local. As duas versões foram preservadas. Confira as duas antes de sincronizar este item.
conflict-remote-deletion = O original não está no Google Drive. A cópia local está segura. Confira o conflito antes de enviá-la.
conflict-deletion-unconfirmed = O item local não foi encontrado. Confira o local original antes de movê-lo para a lixeira do Google Drive.
conflict-cannot-delete = Restaurado: você não pode apagar este item no Google Drive
sync-started = { $email }: sincronizando…
# Inserted in file names, e.g. "report (conflict copy 2026-10-23 14-30).pdf".
conflict-copy-label = cópia em conflito { $date }
sync-conflict = Mantida a versão local, que foi alterada neste computador: { $path }
sync-skipped-shortcut = Atalho do Drive ignorado: { $path }
sync-skipped-locked = Ignorado, o proprietário não permite download: { $path }
sync-failed = Falhou: { $path }: { $error }

status-up-to-date = Atualizado
status-checked-ago = { $minutes ->
    [0] verificado agora
    [one] verificado há 1 minuto
   *[other] verificado há { $minutes } minutos
}
status-starting = Iniciando…
status-checking = Verificando { $email }…
status-syncing = Sincronizando { $email }: { $done } de { $total } arquivos
status-paused = Sincronização pausada
status-problem = Problema em { $email }: { $message }

notify-conflict-title = { $count ->
    [one] Um arquivo foi alterado em dois lugares
   *[other] { $count } arquivos foram alterados em dois lugares
}
notify-attention-title = { $count ->
    [one] 1 item precisa de atenção
   *[other] { $count } itens precisam de atenção
}
notify-problem-title = Não foi possível sincronizar { $email }
notify-mount-failed-title = Não foi possível abrir a pasta do Google Drive de { $email }
notify-upload-failed-title = Ainda não foi possível enviar “{ $name }”
notify-and-more = { $list } e mais { $count }
notify-open = Abrir
notify-background-title = O Revolution Drive continua sincronizando
notify-background-body = Abra-o de novo pelos seus aplicativos para vê-lo. Para parar de sincronizar, escolha Sair no menu dele.

# strftime syntax: https://docs.rs/jiff/latest/jiff/fmt/strtime/
date-format = %d/%m/%Y %H:%M
trash-restored = “{ $name }” foi restaurado em { $location }.
trash-restored-unknown = “{ $name }” foi restaurado.
trash-location-unknown = uma pasta que você não acessa mais

stream-pending = { $count ->
    [one] 1 arquivo gravado antes ainda não estava no Google Drive; enviando.
   *[other] { $count } arquivos gravados antes ainda não estavam no Google Drive; enviando.
}

kept-files-label = arquivos mantidos
mode-kept-files = Os arquivos que só existiam neste computador foram movidos para { $path }.

offline-complete = { $total }, neste computador
offline-progress = { $cached } de { $total } baixados
cache-usage = { $used } em uso, dos quais { $offline } disponíveis offline. Limite: { $limit } (arquivos offline não contam).
cache-cleared = { $freed } liberados. Os arquivos são baixados novamente ao serem abertos.

## CLI

cli-about = Cliente independente do Google Drive para Linux com configuração local do OAuth. Use apenas dados de teste descartáveis.
cli-heading-usage = Uso:
cli-heading-commands = Comandos
cli-heading-arguments = Argumentos
cli-heading-options = Opções
cli-help = Mostrar ajuda
cli-version = Mostrar versão
cli-account-about = Gerenciar contas Google vinculadas
cli-account-list-about = Listar contas vinculadas
cli-account-remove-about = Desvincular uma conta (os arquivos locais são mantidos)
cli-account-remove-email = E-mail da conta a desvincular
cli-account-add-about = Vincular uma conta do Google no navegador
cli-account-status-about = Mostrar o uso de armazenamento das contas vinculadas
cli-account-status-email = Apenas esta conta (padrão: todas)
cli-account-add-waiting = Aguardando o login…
cli-account-add-stream = Todo o Google Drive da conta aparece em { $path } (os arquivos são baixados quando abertos) enquanto o Revolution Drive estiver rodando: o aplicativo, ou "revolution-drive daemon". Para copiar pastas escolhidas para este computador, execute "revolution-drive config mode { $email } mirror".
cli-account-list-empty = Nenhuma conta vinculada.
cli-config-about = Mostrar ou alterar configurações
cli-config-show-about = Mostrar as configurações atuais
cli-config-sync-root-about = Alterar a pasta que contém as contas sincronizadas
cli-config-sync-root-path = Nova pasta de sincronização
cli-sync-about = Escolher o que sincronizar
cli-sync-folders-about = Listar os drives, ou as subpastas de uma pasta, marcando as selecionadas com [x]
cli-sync-folders-folder = Id da pasta (padrão: listar os drives da conta)
cli-sync-select-about = Sincronizar uma pasta e tudo o que há dentro dela
cli-sync-deselect-about = Excluir uma pasta da sincronização (indisponível nesta versão)
cli-sync-folder-id = Id da pasta ou do drive, como mostrado por "sync folders"
cli-account-email = E-mail da conta
cli-settings-sync-root = Pasta de sincronização: { $path }
cli-settings-selection = { $email }: { $count ->
    [0] nada selecionado
    [one] 1 pasta selecionada
   *[other] { $count } pastas selecionadas
}
cli-sync-root-changed = Pasta de sincronização alterada para { $path }. Os arquivos sincronizados foram movidos para lá.
cli-folder-selected = Pasta selecionada. Ela será baixada na próxima sincronização.
cli-folder-deselected = Pasta desmarcada. As cópias locais foram mantidas e não serão mais atualizadas.
cli-no-folders = Nenhuma subpasta.
cli-sync-run-about = Baixar as pastas selecionadas de uma ou de todas as contas
cli-sync-run-email = Apenas esta conta (padrão: todas)
cli-sync-nothing-selected = { $email }: nada selecionado. Escolha pastas com "revolution-drive sync select".
cli-sync-keep-local = Opção antiga indisponível nesta versão
cli-sync-remove-local = A remoção de cópias locais está indisponível nesta versão
cli-folder-deselected-removed = Pasta desmarcada. { $removed ->
    [one] 1 item removido deste computador.
   *[other] { $removed } itens removidos deste computador.
}
cli-daemon-about = Manter as contas sincronizadas em primeiro plano, sem interface gráfica
cli-daemon-started = O Revolution Drive está rodando e verifica o Google Drive a cada { $secs } segundos. Pressione Ctrl+C para parar.
cli-daemon-stopped = Revolution Drive encerrado.
cli-status-about = Mostrar o que o Revolution Drive está fazendo em segundo plano
cli-status-not-running = O Revolution Drive não está rodando em segundo plano. Abra o aplicativo ou execute "revolution-drive daemon".
cli-sync-rerun = Se o serviço em segundo plano estiver inativo, execute o mesmo comando de sincronização após o atraso de segurança.
cli-sync-requested = Pedido enviado ao Revolution Drive em segundo plano para sincronizar agora.
cli-daemon-already-running = O Revolution Drive já está rodando em segundo plano (o aplicativo na bandeja do sistema, ou outro "revolution-drive daemon").
cli-sync-confirm-deletions = Enviar para a lixeira do Google Drive os arquivos apagados neste computador, mesmo que sejam muitos
cli-sync-restore-deletions = Baixar de novo os arquivos apagados neste computador em vez de mandá-los para a lixeira do Google Drive
cli-trash-about = Ver e restaurar itens da lixeira do Google Drive
cli-trash-list-about = Listar o que está na lixeira (guardado por 30 dias)
cli-trash-restore-about = Devolver um item para onde ele estava
cli-trash-item-id = Id do item, como mostrado por "trash list"
cli-trash-empty = A lixeira está vazia.
cli-trash-entry = { $name }  (em { $location })  [{ $id }]
cli-stream-about = Mostrar todo o Google Drive de uma conta numa pasta, baixando os arquivos só quando forem abertos
cli-stream-mountpoint = Pasta onde mostrar (criada se não existir; precisa estar vazia)
cli-stream-mounted = O Google Drive está disponível em { $path }. Pressione Ctrl+C para parar.
cli-stream-unmounted = Pasta do Google Drive fechada.
cli-config-mode-about = Espelhar as pastas selecionadas, ou transmitir todo o Drive (arquivos baixados ao abrir)
cli-config-mode-value = "mirror" (espelhar) ou "stream" (transmitir)
cli-mode-stream = { $email } agora transmite todo o Google Drive na pasta da conta.
cli-mode-mirror = { $email } agora espelha as pastas selecionadas. Escolha-as com "revolution-drive sync select".
cli-stream-already-mounted = { $email } já é transmitida na pasta da conta pelo Revolution Drive em segundo plano.
cli-offline-about = Manter arquivos e pastas transmitidos neste computador, para usá-los sem internet
cli-offline-add-about = Deixar um arquivo ou pasta disponível offline
cli-offline-remove-about = Deixar de manter um arquivo ou pasta offline (continua no Google Drive)
cli-offline-list-about = Listar o que está disponível offline
cli-offline-path = Caminho dentro da pasta de uma conta transmitida, ex.: ~/RevolutionDrive/voce@gmail.com/Meu Drive/Docs
cli-offline-added = “{ $name }” será mantido neste computador. O download acontece em segundo plano.
cli-offline-removed = “{ $name }” não é mais mantido offline.
cli-offline-empty = Nada está disponível offline.
cli-offline-outside = { $path } não está dentro da pasta de uma conta vinculada.
cli-offline-not-streamed = { $email } espelha as pastas, que estão sempre neste computador; o modo offline vale para contas transmitidas.
cli-cache-about = Gerencia o cache dos arquivos transmitidos
cli-cache-show-about = Mostra quanto espaço o cache usa
cli-cache-clear-about = Remove o conteúdo baixado, exceto o que está disponível offline (nada muda no Google Drive)
cli-cache-limit-about = Define quanto espaço o cache pode usar (arquivos offline não contam)
cli-cache-size = Tamanho, ex.: 5G ou 500M
cli-cache-invalid-size = não é um tamanho: use ex.: 5G, 500M ou 1,5G
cli-cache-limit-set = O cache agora pode usar até { $limit }.

## GUI

gui-files-left = { $count ->
    [one] Falta { $count } arquivo
   *[other] Faltam { $count } arquivos
}
gui-export-replace-body = O aplicativo converterá o arquivo { $format } de volta e substituirá todo o conteúdo do documento original do Google. Quem tiver acesso ao documento também verá a alteração. Parte da formatação ou alguns recursos podem ser perdidos.
gui-accounts-title = Contas
gui-no-accounts-title = Nenhuma conta
gui-no-accounts-description = As contas Google vinculadas aparecerão aqui.
gui-load-error-title = Não foi possível carregar as contas
gui-remove-account = Desvincular conta
gui-remove-confirm-title = Desvincular { $email }?
gui-remove-confirm-body = A conta deixará de ser sincronizada. Os arquivos que já estão neste computador serão mantidos.
gui-cancel = Cancelar
gui-remove = Desvincular
gui-add-account = Adicionar conta
gui-add-waiting-title = Entrar com o Google
gui-add-waiting-body = Continue no navegador. Se ele não abriu, use o link abaixo.
gui-open-browser = Abrir página de login
gui-quota-loading = Verificando armazenamento…
gui-quota-error = Não foi possível verificar o armazenamento
gui-main-menu = Menu principal
gui-preferences = Preferências
gui-about = Sobre o Revolution Drive
gui-quit = Sair
gui-about-comments = Cliente independente do Google Drive para Linux com configuração local do OAuth. Use apenas dados de teste descartáveis.
gui-about-contributors = Contribuidores do Revolution Drive
gui-storage = Armazenamento
gui-sync-group = Sincronização
gui-folders = Pastas para sincronizar
gui-folders-count = { $count ->
    [0] Nada selecionado
    [one] 1 pasta selecionada
   *[other] { $count } pastas selecionadas
}
gui-folders-description = Tudo o que estiver dentro de uma pasta selecionada é baixado para este computador.
gui-folders-inherited = Sincronizada porque uma pasta acima dela está selecionada.
gui-no-subfolders = Nenhuma subpasta
gui-sync-now = Sincronizar agora
gui-sync-never = Ainda não sincronizado nesta sessão
gui-syncing = Sincronizando…
gui-report-conflicts = { $count ->
    [one] 1 item precisa de atenção
   *[other] { $count } itens precisam de atenção
}
gui-report-copies = { $count ->
    [one] 1 arquivo alterado nos dois lados, mantido como cópia em conflito
   *[other] { $count } arquivos alterados nos dois lados, mantidos como cópias em conflito
}
gui-report-failures = { $count ->
    [one] 1 item falhou
   *[other] { $count } itens falharam
}
gui-report-skipped = { $count ->
    [one] 1 item ignorado
   *[other] { $count } itens ignorados
}
gui-skipped-shortcut = Atalho do Drive
gui-skipped-locked = O proprietário não permite download
gui-open-folder = Abrir pasta
gui-sync-root = Pasta de sincronização
gui-sync-root-change = Alterar…
gui-sync-root-note = Cada conta ganha a sua própria pasta dentro dela. Ao alterá-la, os arquivos sincronizados são movidos.
gui-deselect-title = Excluir a pasta “{ $name }” da sincronização
gui-deselect-body = A exclusão de pastas da sincronização está desativada nesta versão. Os arquivos neste computador e no Google Drive permanecerão inalterados.
gui-deselect-keep = Opção indisponível
gui-deselect-remove = Remoção indisponível
gui-deselect-removed = { $removed ->
    [one] 1 item removido deste computador
   *[other] { $removed } itens removidos deste computador
}
gui-deselect-kept = { $count ->
    [one] 1 arquivo mantido porque foi alterado neste computador
   *[other] { $count } arquivos mantidos porque foram alterados neste computador
}
gui-deselect-kept-files = Pasta desmarcada. Os arquivos foram mantidos e não serão mais atualizados.
gui-background-group = Segundo plano
gui-autostart = Iniciar com a sessão
gui-autostart-subtitle = Manter os arquivos sincronizados pela bandeja do sistema, sem abrir a janela
gui-autostart-reason = Manter seu Google Drive sincronizado desde que você entra na sessão
gui-autostart-failed = Não foi possível mudar o início com a sessão: { $details }
gui-host-elsewhere = Outro processo do Revolution Drive (como "revolution-drive daemon") já está sincronizando em segundo plano.
tray-open = Abrir Revolution Drive
tray-sync-now = Sincronizar agora
tray-pause = Pausar sincronização
tray-resume = Retomar sincronização
tray-quit = Sair
gui-deletions-title = { $count } arquivos apagados neste computador
gui-deletions-body = Mandá-los também para a lixeira do Google Drive, onde podem ser restaurados por 30 dias? Ou baixá-los de novo?
gui-deletions-restore = Restaurar arquivos
gui-deletions-trash = Mover para a lixeira
gui-sync-title = Sincronização
gui-shared-drives = Drives compartilhados
gui-shared-drives-description = Drives compartilhados com você pela sua equipe ou organização.
gui-notifications = Notificações
gui-notifications-subtitle = Avisar sobre conflitos e problemas na sincronização
gui-trash = Lixeira do Google Drive
gui-trash-subtitle = Restaurar itens apagados nos últimos 30 dias
gui-trash-empty-title = A lixeira está vazia
gui-trash-empty-description = Os itens apagados do Google Drive ficam aqui por 30 dias.
gui-trash-restore = Restaurar
gui-trash-entry = Em { $location }
gui-trash-entry-dated = Em { $location } · apagado em { $date }
gui-mode = Modo
gui-mode-mirror = Espelhar pastas selecionadas
gui-mode-stream = Transmitir todo o Drive
gui-mode-mirror-subtitle = As pastas escolhidas são copiadas para este computador e funcionam offline
gui-mode-stream-subtitle = Tudo é mostrado; os arquivos são baixados quando abertos
gui-mode-stream-title = Transmitir todo o Drive?
gui-mode-stream-body = A pasta da conta vai mostrar todo o seu Google Drive, baixando os arquivos só quando forem abertos. As cópias baixadas são removidas deste computador (elas continuam no Google Drive e aparecem de novo na pasta). Arquivos que só existem neste computador são movidos para uma pasta separada, nunca apagados.
gui-mode-stream-action = Transmitir
gui-mode-mirror-title = Espelhar pastas selecionadas?
gui-mode-mirror-body = A pasta da conta vai guardar cópias das pastas que você escolher, sincronizadas e disponíveis offline. Escolha-as em Pastas para sincronizar.
gui-mode-mirror-action = Espelhar
gui-mode-switched = Modo alterado.
gui-offline = Disponível offline
gui-offline-subtitle = Arquivos e pastas mantidos neste computador, para usar sem internet
gui-offline-description = Eles são baixados por inteiro e mantidos atualizados. O resto só é baixado quando aberto.
gui-offline-empty = Nada ainda. Adicione arquivos ou pastas com os botões acima.
gui-offline-add-file = Adicionar um arquivo
gui-offline-add-folder = Adicionar uma pasta
gui-offline-remove = Deixar de manter offline
gui-cache-group = Arquivos Transmitidos
gui-cache-description = Contas no modo Transmitir guardam em cache o que você abre, para abrir mais rápido da próxima vez.
gui-cache-usage = Espaço em Uso
gui-cache-calculating = Calculando…
gui-cache-limit = Limite do Cache
gui-cache-limit-subtitle = Acima dele, o conteúdo mais antigo é removido; arquivos offline não contam
gui-cache-clear = Limpar Cache
gui-cache-clear-subtitle = Libera o espaço; arquivos offline são mantidos
gui-cache-clear-action = Limpar
gui-cache-clear-title = Limpar o cache?
gui-cache-clear-body = O conteúdo baixado é removido deste computador, exceto os arquivos disponíveis offline. Nada muda no Google Drive; os arquivos são baixados novamente ao serem abertos.

## Errors

error-account-not-found = Nenhuma conta com o e-mail { $email }.
error-invalid-email = Endereço de e-mail inválido: { $email }
error-storage = Não foi possível acessar os dados armazenados: { $details }
error-no-config-dir = Não foi possível determinar o diretório de configuração ($HOME está definido?).
error-missing-credentials = Não há credenciais salvas para { $email }. Adicione a conta novamente.
error-auth = Falha na autorização. Verifique a conexão e tente de novo. Se o acesso foi revogado, vincule a conta novamente.
error-credentials = Não foi possível acessar o chaveiro do sistema: { $details }
error-drive = Falha na requisição ao Google Drive: { $details }
error-oauth-client-missing = Importe um cliente de computador com account import ou escolha um perfil salvo com account add --profile.
error-invalid-sync-root = Escolha um caminho absoluto sem links simbólicos e separado dos dados privados do aplicativo. { $path }
error-not-a-folder = Não é uma pasta: { $id }
error-sync-in-progress = Esta conta já está sendo sincronizada, por este ou por outro processo do Revolution Drive.
error-dbus = Não foi possível usar o barramento da sessão (D-Bus): { $details }
error-local-folder-missing = A pasta sincronizada { $path } não foi encontrada (um disco desmontado?). Nada foi alterado no Google Drive; a sincronização continua quando a pasta voltar.
error-mass-deletion = { $count } arquivos foram apagados neste computador. Confirme antes de eles irem para a lixeira do Google Drive, ou restaure-os.
error-folder-exists = Já existe uma pasta em { $path }. Escolha outro local, ou mova ou remova essa pasta antes.
error-mount = Não foi possível mostrar o Google Drive em { $path }: { $details }
error-pending-uploads = { $count ->
    [one] 1 arquivo gravado na pasta transmitida ainda não está no Google Drive. Tente de novo depois que ele for enviado.
   *[other] { $count } arquivos gravados na pasta transmitida ainda não estão no Google Drive. Tente de novo depois que forem enviados.
}
error-mount-not-empty = A pasta { $path } não está vazia, então o Google Drive transmitido não pode ser mostrado nela. Mova o conteúdo dela para outro lugar.

# First-run accessibility labels for installed application checks.
gui-oauth-setup-title = Configurar o login do Google
gui-language-label = Idioma
gui-language-system = Idioma do sistema
gui-language-name = Português (Brasil)
gui-apply = Aplicar
gui-oauth-setup-body = Selecione + para importar o JSON de um cliente OAuth para computador ou inserir os dados dele. Digite sua senha do Google somente no site do Google no navegador.
gui-oauth-saved = Usar perfil salvo
gui-oauth-custom = Salvar cliente e continuar
gui-oauth-import = Importar JSON
gui-oauth-client-id = ID do cliente OAuth
gui-oauth-client-secret = Chave secreta do cliente OAuth
gui-keyring-title = Armazenamento seguro indisponível
gui-keyring-body = Desbloqueie o chaveiro do sistema e tente novamente. O acesso está pausado até o armazenamento estar disponível.
gui-retry = Tentar novamente
cli-oauth-import = Salvar um cliente OAuth para computador de um arquivo JSON ou digitar os dois valores em um terminal privado
cli-oauth-forget = Remover um perfil local de cliente OAuth sem uso
error-oauth-remove = Não foi possível remover este perfil. Verifique o chaveiro e desconecte as contas vinculadas primeiro.
error-oauth-input = Cliente inválido. Verifique o arquivo JSON ou digite os dois valores em um terminal ou no aplicativo.
oauth-input-guidance = Importe um cliente OAuth para computador ou insira os dados dele. Digite sua senha do Google somente no site do Google no navegador.
error-isolation = Confira a conta, as pastas montadas e a seleção off-line. Tente novamente quando as outras alterações terminarem.
error-vault-durability = A alteração das credenciais está ativa. Ela pode ser perdida se ocorrer uma falha. Confira o perfil e a conta antes de tentar novamente.

# Safety review actions. Keep the desktop notification free of private details.
mass-notification = Atividade incomum em arquivos detectada. A sincronização de todas as contas está pausada.
mass-details = Mostrar detalhes das alterações
mass-close = Fechar aplicativo
mass-approve = Tenho a situação sob controle
recovery-paused = Banco de dados restaurado. A sincronização ficará pausada até você analisar e aprovar o relatório atual, mesmo sem diferenças.
recovery-keep = Manter em pausa
recovery-approve = Aprovar e retomar a sincronização
history-privacy = O Revolution Drive armazena o conteúdo dos arquivos e os metadados no histórico sem criptografá-los.
history-restore = Restaurar como uma nova versão e sincronizar
history-copy = Restaurar como arquivo separado. A cópia será enviada se estiver em uma pasta sincronizada.
history-save = Salvar como. O arquivo será enviado se você o salvar em uma pasta sincronizada.
space-shortfall = São necessários { $required }. Há { $available } disponíveis. Libere mais { $missing }. O arquivo atual permanece inalterado.
mass-count =
    { $count ->
        [one] { $count } arquivo
       *[other] { $count } arquivos
    }

recovery-blocked = A sincronização está pausada. Verifique o armazenamento local privado, a compatibilidade dos bancos de dados e a recuperação. Preserve os bancos de dados e os arquivos pendentes.

profile-create = Criar um novo perfil local
profile-needed = Em uma instalação nova, crie aqui um perfil local ou execute revolution-drive initialize. Se já usou esta instalação, pare e verifique onde estão os dados.
backup-failed = Falha ao criar a cópia do banco de dados. Preserve as cópias existentes e verifique o armazenamento local.

analysis-run = Executar análise de recuperação
analysis-incomplete = A análise está incompleta ou desatualizada. A sincronização continua pausada. Verifique o acesso e repita a análise.
analysis-report = Incidente { $incident }, revisão { $revision }. Cópia de { $date }. Cópias rejeitadas { $rejected }. Contas { $accounts }. Registros verificados { $verified }. Diferenças ou verificações pendentes { $differences }. Sincronização pausada.
analysis-prompt = Digite APPROVE para aprovar o relatório e permitir a sincronização após nova verificação. Pressione Enter para manter a pausa.

reconstruct-start = Configurar as contas novamente
reconstruct-needed = Escolha uma pasta de sincronização nova e vazia. Os arquivos anteriores e as alterações não enviadas permanecerão no local original.
setup-missing = O banco de sincronização e os backups correspondentes estão ausentes.
setup-rejected = O banco de sincronização está ausente. Nenhum backup passou na verificação.
setup-damaged = O banco de sincronização está danificado. Não há backup válido.
setup-retry = Repetir detecção
setup-folder = Caminho completo de uma pasta nova e vazia
setup-invalid = Verifique as contas e a pasta. Use um local acessível e vazio fora das pastas anteriores e dos dados do aplicativo.
setup-summary = Confirme cada local anterior e novo. Configurações antigas podem não identificar a pasta original. Escolha uma pasta nova e vazia. O trabalho pendente fica no perfil anterior. Os downloads só começam após selecionar as pastas novamente.
setup-confirm = Digite SETUP para confirmar esta conta.
setup-apply = Confirmar novos locais
setup-done = Configuração salva. Reabra o aplicativo e escolha as pastas de cada conta.
review-count = Bloqueios pendentes { $count }
review-select = Selecionar arquivos visíveis
review-sort = Inverter ordem de contas e caminhos
review-local = Usar local
review-drive = Usar Drive
review-both = Manter ambas
review-later = Mais tarde
review-preview = Compatíveis { $apply } · Ignorados por segurança { $skip }
review-save = Salvar estas decisões
review-queued = Esta edição local está na fila. O envio ainda não começou.
review-queued-local = Após a aprovação, o aplicativo salvará uma cópia privada da versão do Drive. A atualização na fila substituirá essa versão para todos os colaboradores.
review-queued-drive = A aprovação cancela o envio na fila. O aplicativo salvará a edição local em uma cópia privada de recuperação antes de baixar a versão do Drive.
review-queued-both = A aprovação cancela a atualização na fila. O Drive mantém o original. O aplicativo salvará uma cópia privada da edição e enviará outro arquivo com o nome a seguir. Os colaboradores poderão vê-lo.
review-queued-later = A edição continuará na fila. A recuperação e a sincronização continuarão pausadas.
review-local-body = O arquivo local substituirá a versão do Drive para todos após salvar uma cópia protegida.
review-drive-body = Baixar a versão do Drive. As alterações locais ficam em uma cópia privada.
review-both-body = O Drive mantém o nome. A edição local será sincronizada com o nome a seguir e poderá ser vista por colaboradores. Uma cópia particular da edição também será salva.
problems-title = Problemas
problem-retry = Tentar transferência novamente
problem-retry-all = Tentar novamente todas as transferências permitidas
problem-stale = O problema está indisponível ou mudou. Confira os problemas atuais.
problem-empty = Não há problemas no momento
problem-queued = Na fila para verificação na próxima sincronização permitida.
problem-unconfirmed = Não foi possível confirmar o envio
problem-allocation = Não foi possível reservar identificadores no Drive. Os arquivos continuam no dispositivo. Verifique o acesso e tente novamente após o prazo do provedor.
problem-failed = Falha no envio
problem-wait = Envio pendente
problem-rounds = Envios { $writes } · Verificações { $checks } · Última tentativa { $time } · Próxima tentativa a partir de { $next }
problem-permissions = Confira o acesso e o espaço disponível antes de tentar novamente.
problem-verify = Resultado desconhecido. Mantenha as duas versões. A nova tentativa verifica a transferência original sem reenviar.
problem-rejected = O serviço recusou a solicitação. Tente novamente após a espera.
problem-offline = Verifique a conexão
problem-conflict = Confira os conflitos antes de continuar
problem-download = Verifique o download e o espaço disponível
problem-signin = Verifique o login e desbloqueie o chaveiro
problem-storage = Confira o espaço, as permissões e os backups
problem-technical = Mostrar detalhes técnicos
problem-copy = Copiar erro sem dados privados
tray-active = Sincronizando
reminder-label = Lembretes de problemas
reminder-auto = Automático
reminder-5 = A cada 5 minutos
reminder-15 = A cada 15 minutos
reminder-30 = A cada 30 minutos
reminder-60 = A cada 60 minutos
reminder-once = Apenas a primeira notificação
review-accounts = Todas as contas
review-types = Todas as diferenças
review-competing = Ambas as versões
review-local-only = Somente local
review-drive-only = Somente no Drive
review-pending = Operações pendentes
review-identity = Não foi possível verificar o item original e as duas versões. Mantenha todas as cópias e verifique o acesso. Depois, compare novamente ou procure outro backup.
review-generation = O backup pode não incluir operações recentes. Preserve os dados e procure um backup verificado mais recente.
review-operation = Uma operação ou conflito está sem confirmação. Preserve os dados pendentes.
review-access = Verifique a pasta local, a montagem e as permissões de leitura e compare novamente.
review-provider = O Drive não conseguiu verificar os arquivos atuais. Verifique a conexão e o acesso e compare novamente.
review-changed = O perfil ou a seleção mudou. Verifique as contas e compare novamente.
review-owner = A conta original está indisponível. Verifique a lista de contas e o acesso.
# Frozen observation counts. Each rule shows distinct files / threshold and its own window.
mass-total = Arquivos distintos observados nos { $seconds } s anteriores à pausa — { $files }.
mass-breakdown = Adicionados { $add } · Conteúdo alterado ou substituído { $replace } · Excluídos { $remove } · Renomeados { $rename } · Extensão alterada { $extension } · Apenas movidos { $move }. Um arquivo pode aparecer em várias categorias. Alterar a extensão também conta como mudança de nome. Preserve os arquivos pendentes e verifique todos os dispositivos antes de retomar.
mass-held = A sincronização de todas as contas está pausada.
problem-deletions = Revise as exclusões locais antes de continuar.
mass-detected = O intervalo indica quando as alterações foram detectadas. Não se sabe quando os arquivos foram editados.
mass-limited = Alguns detalhes estão indisponíveis. A sincronização de todas as contas continua pausada.
mass-scope = Detecção em { $when } · Contas afetadas { $accounts }
mass-incoming = Do Drive para este dispositivo
mass-outgoing = Deste dispositivo para o Drive
mass-revision = Revisão do incidente { $revision } · Pastas afetadas { $folders }
mass-unavailable = A sincronização de todas as contas está pausada. Os dados salvos são insuficientes para confirmar a contagem de arquivos ou a causa da pausa. Preserve os arquivos pendentes e verifique todos os dispositivos.
mass-all = Todas as alterações
mass-content = Alterações de conteúdo
mass-deletions = Exclusões
mass-renames = Mudanças de nome
mass-extensions = Mudanças de extensão
mass-trigger = Causa da pausa — { $name } · { $count } / { $threshold } em { $seconds } s
mass-rule = Abaixo do limite — { $name } · { $count } / { $threshold } em { $seconds } s
problem-schedule = Solicitações ao Drive pausadas
problem-schedule-detail = Não foi possível verificar o intervalo até a próxima solicitação. Mantenha os arquivos do perfil e peça ajuda para verificar a programação. Abrir esta mensagem não retoma as solicitações.
problem-mount = Não foi possível iniciar o Stream. Verifique a pasta de montagem e o cache privado.
setup-protected = Os dados pendentes ficam no perfil anterior. A lista inclui apenas entradas verificadas do Stream. Outros arquivos ainda podem precisar de recuperação.
setup-inspect = Ver arquivos pendentes do Stream

## Diagnostics and recovery review
diag-title = Diagnóstico
diag-advanced = Avançado
diag-status = Estado do aplicativo
diag-activity = Histórico de atividades
diag-databases = Bancos de dados
diag-backups = Backups
diag-journal = Registro de operações
diag-report = Relatório de diagnóstico
diag-check = Verificar a integridade novamente
diag-checked = Última verificação
diag-stable = Estado local verificado. Consulte o histórico de mudanças e veja o acesso às contas em Problemas.
diag-limited = Algumas verificações estão indisponíveis. Confira o armazenamento e tente de novo. A sincronização não foi autorizada.
diag-verified = Verificado
diag-unavailable = Indisponível
diag-state = Registros e operações pendentes
diag-index = Índice de navegação do Stream
diag-versions = Índice de versões
diag-automatic = O Revolution Drive salva pontos de recuperação automaticamente. Escolha um backup verificado para revisar as alterações antes de retomar a sincronização.
diag-point = Ponto de recuperação automático
diag-audit = Última verificação completa do registro
diag-active = Dados ativos do registro
diag-snapshot-size = Backups dos bancos de dados
diag-incident-files = Arquivos de incidentes de recuperação
diag-incident-allocated = Espaço em disco usado pelos arquivos de recuperação
diag-reserved-here = Espaço reservado para esta instalação
diag-space-shortfall = Espaço adicional necessário para a maior operação em espera
diag-reserved-volume = Total reservado neste volume, incluindo esta instalação
diag-allocated = Espaço em disco usado pelos backups e pelo registro
diag-wal = Registro de gravação do banco de dados
diag-growth = O espaço de recuperação está crescendo de forma inesperada. Verifique os backups incompletos e o espaço disponível.
diag-retention-waiting = Cópias extras são mantidas enquanto um leitor ou ponto de restauração precisar delas ou até a manutenção terminar.
diag-pinned = As alterações pendentes ainda precisam do histórico anterior. Os dados protegidos foram mantidos.
diag-hourly = Por hora
diag-daily = Diário
diag-pre-migration = Antes da atualização
diag-pre-recovery = Antes da recuperação
diag-copies = Backups verificados { $valid } · Recusados na verificação de identidade ou integridade { $bad }
diag-restore = Restaurar em isolamento
diag-restore-body = O original será mantido. A sincronização ficará pausada até nova comparação e aprovação. Feche os outros clientes.
diag-done = Verifique novamente para ver o novo estado.
diag-rescan = Procurar backups mais recentes
diag-interval = Intervalo verificado { $start } – { $end } · { $size } B. Backups e operações pendentes protegem registros anteriores.
diag-technical = Detalhes técnicos
diag-reveal = Verificar acesso e mostrar nomes locais
diag-search = Pesquisar atividade
diag-date = Data ou hora
diag-action = Ação
diag-result = Resultado
diag-next = Próxima página
diag-prev = Página anterior
diag-empty = Nenhum registro correspondente no histórico disponível.
diag-hour = Última hora
diag-day = Últimas 24 horas
diag-week = Últimos 7 dias
diag-custom = Intervalo personalizado
diag-from = De, por exemplo 2026-01-01T10:00:00Z
diag-until = Até (sem incluir), por exemplo 2026-01-01T12:00:00+01:00
diag-preview = Visualizar os dois arquivos
diag-save = Salvar ZIP local
diag-saved = ZIP salvo localmente.
diag-total = Mudanças registradas no período { $count }
diag-partial = Cobertura parcial. Eventos antigos, versões do sistema e verificações indisponíveis podem faltar.
diag-private = Sem nomes, caminhos ou registros brutos. Escolha um novo arquivo fora das pastas gerenciadas. Nada é enviado. Você decide se quer compartilhar.
diag-failed = Confira datas, espaço e acesso. Atualize a prévia e escolha um novo arquivo local.
diag-ack = Revisei o resumo final
diag-ack-cli = Digite REVIEW após revisar o resumo atual.
diag-held = Aprovar recuperação e manter a pausa
diag-require = Salve todas as decisões e revise o resumo final. Outras pausas continuam em vigor.
diag-skipped = Excluído desta escolha
diag-cursor = Verificação em segundo plano
diag-name = Nome do Stream
diag-mapping = Associação de arquivo
diag-operation = Operação de arquivo
diag-upload = Envio
diag-download = Download
diag-trash = Mover para a lixeira
diag-conflict = Conflito
diag-queued = Na fila
diag-sending = Em andamento
diag-uncertain = Resultado desconhecido
diag-confirmed = Confirmado
diag-preserved = Preservado
diag-retry = Nova tentativa pendente
diag-recorded = Registrado
diag-blocked = Bloqueado
diag-class-manual = Manual
diag-reopen = A sincronização está pausada. Feche todos os clientes do Revolution Drive e abra o aplicativo novamente para revisar esta cópia.
diag-recovered-creates = Operações do Drive verificadas após a perda da resposta · { $count }
diag-recovered = Transações verificadas desde o backup { $count }
diag-approved = Recuperação aprovada. A sincronização continua pausada.
diag-gap = Não é possível verificar o intervalo { $start } – { $end }. Mantenha a pausa. Confira o armazenamento e procure um backup verificado mais recente.
diag-coverage = Histórico disponível · { $dates }
diag-advice = Confira o armazenamento e o acesso às contas em Problemas. Revise a recuperação antes de retomar.

temporary-title = Sincronizar arquivos temporários
temporary-help = Vale para todas as contas. Aplique as alterações abaixo. Documentos finalizados são sincronizados mesmo com a opção desativada. Ativá-la pode compartilhar arquivos incompletos e excluir uma cópia sincronizada pode mover o arquivo para a lixeira do Drive. Desativá-la mantém as cópias existentes.
temporary-patterns = Nomes temporários, um padrão por linha. Por exemplo, *.tmp corresponde a nomes que terminam em .tmp. Use ? para um caractere e * para qualquer quantidade. Maiúsculas e minúsculas são diferentes.
temporary-reset = Restaurar padrões
temporary-invalid = Use até 64 padrões de nome com no máximo 255 bytes cada. Remova linhas vazias, caminhos, caracteres de controle e padrões formados apenas por curingas.
temporary-saved = Configurações de arquivos temporários salvas.
temporary-failed = Não foi possível salvar. Aguarde o fim da sincronização e reabra as configurações.
review-search = Pesquisar arquivos e contas
diag-protection-deferred = Não há espaço livre suficiente para continuar. Libere espaço na unidade afetada. O Revolution Drive fará uma nova verificação automaticamente.
diag-protection-held = Não foi possível verificar a proteção. As alterações estão pausadas. Verifique o espaço livre e o relatório de recuperação. Feche todos os clientes e reinicie para verificar novamente.
diag-protection-check = Abra o diagnóstico e verifique a proteção automática.
diag-interrupted-trial = Restaram arquivos de um teste de migração ou recuperação. Preserve esses arquivos para análise e verifique novamente.
diag-incomplete-copy = Um backup incompleto impede a limpeza do histórico. Restaure os arquivos ausentes e verifique novamente.
diag-before-repair = Antes do reparo
diag-epoch = Geração do registro
diag-archive-chain = Histórico arquivado
diag-copy-chain = Histórico desde esta cópia
diag-broken-chain = Falha na verificação
problem-parent-access = O Drive não confirmou a permissão para adicionar itens a uma pasta. Confira o acesso e tente de novo após o período de espera.
