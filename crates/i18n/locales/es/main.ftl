app-name = Revolution Drive
desktop-comment = Cliente de Google Drive en desarrollo
desktop-description = Cliente independiente de Google Drive para Linux con configuración local de OAuth. Usa solo datos de prueba desechables.

## Shared

# Used to format sizes such as "1.5 GB".
decimal-separator = ,
account-removed = Cuenta { $email } desvinculada. Sus archivos locales se conservaron.
account-added = Cuenta { $email } vinculada.
quota-used = { $used } de { $total } usados ({ $free } libres)
quota-used-unlimited = { $used } usados
auth-callback-success = Vuelve a Revolution Drive para comprobar el resultado del inicio de sesión. Puedes cerrar esta pestaña.
auth-callback-failure = No se completó el inicio de sesión. Vuelve a Revolution Drive e inténtalo de nuevo.

# Folders created inside each account folder. Chosen once, on first use.
folder-my-drive = Mi unidad
folder-shared-drives = Unidades compartidas
sync-progress = { $done } de { $total } archivos, { $bytes_done } de { $bytes_total }
sync-part-downloaded = { $count ->
    [one] 1 descargado ({ $bytes })
   *[other] { $count } descargados ({ $bytes })
}
sync-part-uploaded = { $count ->
    [one] 1 subido ({ $bytes })
   *[other] { $count } subidos ({ $bytes })
}
sync-part-moved = { $count ->
    [one] 1 movido
   *[other] { $count } movidos
}
sync-part-removed = { $count ->
    [one] 1 eliminado de este equipo
   *[other] { $count } eliminados de este equipo
}
sync-part-trashed = { $count ->
    [one] 1 enviado a la papelera de Drive
   *[other] { $count } enviados a la papelera de Drive
}
sync-part-copies = { $count ->
    [one] 1 copia en conflicto
   *[other] { $count } copias en conflicto
}
sync-part-delayed = Operaciones en espera por el retraso de seguridad: { $count }
sync-part-nothing = nada cambió
sync-conflict-copy = Cambió aquí y en Google Drive; tu versión se conservó como { $path }
conflict-type-clash = Se dejó como está: un archivo y una carpeta tienen el mismo nombre
conflict-read-only = Tus cambios se quedan en este equipo: no puedes editar este archivo en Google Drive
conflict-local-version = No se pudo verificar la copia local. Se conservaron ambas versiones. Revísalas antes de sincronizar este elemento.
conflict-remote-deletion = El original no está en Google Drive. La copia local está a salvo. Revisa el conflicto antes de subirla.
conflict-deletion-unconfirmed = Falta el elemento local. Revisa su ubicación original antes de moverlo a la papelera de Google Drive.
conflict-cannot-delete = Restaurado: no puedes eliminar este elemento en Google Drive
sync-started = { $email }: sincronizando…
# Inserted in file names, e.g. "report (conflict copy 2026-10-23 14-30).pdf".
conflict-copy-label = copia en conflicto { $date }
sync-conflict = Se conservó la versión local, que cambió en este equipo: { $path }
sync-skipped-shortcut = Acceso directo de Drive omitido: { $path }
sync-skipped-locked = Omitido, el propietario no permite descargarlo: { $path }
sync-failed = Falló: { $path }: { $error }

status-up-to-date = Actualizado
status-checked-ago = { $minutes ->
    [0] comprobado ahora
    [one] comprobado hace 1 minuto
   *[other] comprobado hace { $minutes } minutos
}
status-starting = Iniciando…
status-checking = Comprobando { $email }…
status-syncing = Sincronizando { $email }: { $done } de { $total } archivos
status-paused = Sincronización en pausa
status-problem = Problema con { $email }: { $message }

notify-conflict-title = { $count ->
    [one] Un archivo cambió en dos lugares
   *[other] { $count } archivos cambiaron en dos lugares
}
notify-attention-title = { $count ->
    [one] 1 elemento necesita atención
   *[other] { $count } elementos necesitan atención
}
notify-problem-title = No se pudo sincronizar { $email }
notify-mount-failed-title = No se pudo abrir la carpeta de Google Drive de { $email }
notify-upload-failed-title = Aún no se pudo subir «{ $name }»
notify-and-more = { $list } y { $count } más
notify-open = Abrir
notify-background-title = Revolution Drive sigue sincronizando
notify-background-body = Ábrelo de nuevo desde tus aplicaciones para verlo. Para dejar de sincronizar, elige Salir en su menú.

# strftime syntax: https://docs.rs/jiff/latest/jiff/fmt/strtime/
date-format = %d/%m/%Y %H:%M
trash-restored = “{ $name }” se restauró en { $location }.
trash-restored-unknown = “{ $name }” se restauró.
trash-location-unknown = una carpeta a la que ya no tienes acceso

stream-pending = { $count ->
    [one] 1 archivo guardado antes aún no estaba en Google Drive; subiéndolo.
   *[other] { $count } archivos guardados antes aún no estaban en Google Drive; subiéndolos.
}

kept-files-label = archivos conservados
mode-kept-files = Los archivos que solo existían en este equipo se movieron a { $path }.

offline-complete = { $total }, en este equipo
offline-progress = { $cached } de { $total } descargados
cache-usage = { $used } en uso, de los cuales { $offline } disponibles sin conexión. Límite: { $limit } (los archivos sin conexión no cuentan).
cache-cleared = Se liberaron { $freed }. Los archivos se descargan de nuevo al abrirlos.

## CLI

cli-about = Cliente independiente de Google Drive para Linux con configuración local de OAuth. Usa solo datos de prueba desechables.
cli-heading-usage = Uso:
cli-heading-commands = Comandos
cli-heading-arguments = Argumentos
cli-heading-options = Opciones
cli-help = Mostrar ayuda
cli-version = Mostrar versión
cli-account-about = Administrar cuentas de Google vinculadas
cli-account-list-about = Listar cuentas vinculadas
cli-account-remove-about = Desvincular una cuenta (los archivos locales se conservan)
cli-account-remove-email = Correo de la cuenta a desvincular
cli-account-add-about = Vincular una cuenta de Google en el navegador
cli-account-status-about = Mostrar el uso de almacenamiento de las cuentas vinculadas
cli-account-status-email = Solo esta cuenta (predeterminado: todas)
cli-account-add-waiting = Esperando a que inicies sesión…
cli-account-add-stream = Todo el Google Drive de la cuenta aparece en { $path } (los archivos se descargan al abrirlos) mientras Revolution Drive esté en ejecución: la aplicación, o "revolution-drive daemon". Para copiar carpetas elegidas a este equipo, ejecuta "revolution-drive config mode { $email } mirror".
cli-account-list-empty = No hay cuentas vinculadas.
cli-config-about = Mostrar o cambiar la configuración
cli-config-show-about = Mostrar la configuración actual
cli-config-sync-root-about = Cambiar la carpeta que contiene las cuentas sincronizadas
cli-config-sync-root-path = Nueva carpeta de sincronización
cli-sync-about = Elegir qué sincronizar
cli-sync-folders-about = Listar las unidades, o las subcarpetas de una carpeta, marcando las seleccionadas con [x]
cli-sync-folders-folder = Id de la carpeta (predeterminado: listar las unidades de la cuenta)
cli-sync-select-about = Sincronizar una carpeta y todo su contenido
cli-sync-deselect-about = Excluir una carpeta de la sincronización (no disponible en esta versión)
cli-sync-folder-id = Id de la carpeta o unidad, como lo muestra "sync folders"
cli-account-email = Correo de la cuenta
cli-settings-sync-root = Carpeta de sincronización: { $path }
cli-settings-selection = { $email }: { $count ->
    [0] nada seleccionado
    [one] 1 carpeta seleccionada
   *[other] { $count } carpetas seleccionadas
}
cli-sync-root-changed = Carpeta de sincronización cambiada a { $path }. Los archivos sincronizados se movieron allí.
cli-folder-selected = Carpeta seleccionada. Se descargará en la próxima sincronización.
cli-folder-deselected = Carpeta deseleccionada. Se conservaron las copias locales y ya no se actualizarán.
cli-no-folders = No hay subcarpetas.
cli-sync-run-about = Descargar las carpetas seleccionadas de una o de todas las cuentas
cli-sync-run-email = Solo esta cuenta (predeterminado: todas)
cli-sync-nothing-selected = { $email }: nada seleccionado. Elige carpetas con "revolution-drive sync select".
cli-sync-keep-local = Opción antigua no disponible en esta versión
cli-sync-remove-local = La eliminación de copias locales no está disponible en esta versión
cli-folder-deselected-removed = Carpeta deseleccionada. { $removed ->
    [one] 1 elemento eliminado de este equipo.
   *[other] { $removed } elementos eliminados de este equipo.
}
cli-daemon-about = Mantener las cuentas sincronizadas en primer plano, sin interfaz gráfica
cli-daemon-started = Revolution Drive está en ejecución y revisa Google Drive cada { $secs } segundos. Pulsa Ctrl+C para detenerlo.
cli-daemon-stopped = Revolution Drive se detuvo.
cli-status-about = Mostrar qué está haciendo Revolution Drive en segundo plano
cli-status-not-running = Revolution Drive no se está ejecutando en segundo plano. Abre la aplicación o ejecuta "revolution-drive daemon".
cli-sync-rerun = Si el servicio en segundo plano no está en ejecución, vuelve a ejecutar el mismo comando de sincronización tras el retraso de seguridad.
cli-sync-requested = Se pidió al Revolution Drive en segundo plano que sincronice ahora.
cli-daemon-already-running = Revolution Drive ya se está ejecutando en segundo plano (la aplicación en la bandeja del sistema u otro "revolution-drive daemon").
cli-sync-confirm-deletions = Enviar a la papelera de Google Drive los archivos eliminados en este equipo, aunque sean muchos
cli-sync-restore-deletions = Volver a descargar los archivos eliminados en este equipo en lugar de enviarlos a la papelera de Google Drive
cli-trash-about = Ver y restaurar elementos de la papelera de Google Drive
cli-trash-list-about = Listar lo que hay en la papelera (se guarda 30 días)
cli-trash-restore-about = Devolver un elemento a donde estaba
cli-trash-item-id = Id del elemento, como lo muestra "trash list"
cli-trash-empty = La papelera está vacía.
cli-trash-entry = { $name }  (en { $location })  [{ $id }]
cli-stream-about = Mostrar todo el Google Drive de una cuenta en una carpeta, descargando los archivos solo cuando se abren
cli-stream-mountpoint = Carpeta donde mostrarlo (se crea si no existe; debe estar vacía)
cli-stream-mounted = Google Drive está disponible en { $path }. Pulsa Ctrl+C para detener.
cli-stream-unmounted = Carpeta de Google Drive cerrada.
cli-config-mode-about = Reflejar las carpetas seleccionadas, o transmitir todo el Drive (archivos descargados al abrirlos)
cli-config-mode-value = "mirror" (reflejar) o "stream" (transmitir)
cli-mode-stream = { $email } ahora transmite todo su Google Drive en su carpeta.
cli-mode-mirror = { $email } ahora refleja las carpetas seleccionadas. Elígelas con "revolution-drive sync select".
cli-stream-already-mounted = { $email } ya se transmite en su carpeta desde el Revolution Drive en segundo plano.
cli-offline-about = Conservar archivos y carpetas transmitidos en este equipo, para usarlos sin internet
cli-offline-add-about = Hacer que un archivo o carpeta esté disponible sin conexión
cli-offline-remove-about = Dejar de conservar un archivo o carpeta sin conexión (sigue en Google Drive)
cli-offline-list-about = Listar lo que está disponible sin conexión
cli-offline-path = Ruta dentro de la carpeta de una cuenta transmitida, p. ej. ~/RevolutionDrive/tu@gmail.com/Mi unidad/Docs
cli-offline-added = «{ $name }» se conservará en este equipo. Se descarga en segundo plano.
cli-offline-removed = «{ $name }» ya no se conserva sin conexión.
cli-offline-empty = No hay nada disponible sin conexión.
cli-offline-outside = { $path } no está dentro de la carpeta de una cuenta vinculada.
cli-offline-not-streamed = { $email } refleja sus carpetas, que siempre están en este equipo; el modo sin conexión es para cuentas transmitidas.
cli-cache-about = Gestiona la caché de los archivos transmitidos
cli-cache-show-about = Muestra cuánto espacio usa la caché
cli-cache-clear-about = Elimina el contenido descargado, excepto lo disponible sin conexión (nada cambia en Google Drive)
cli-cache-limit-about = Define cuánto espacio puede usar la caché (los archivos sin conexión no cuentan)
cli-cache-size = Tamaño, p. ej. 5G o 500M
cli-cache-invalid-size = no es un tamaño: usa p. ej. 5G, 500M o 1,5G
cli-cache-limit-set = La caché ahora puede usar hasta { $limit }.

## GUI

gui-files-left = { $count ->
    [one] Queda { $count } archivo
   *[other] Quedan { $count } archivos
}
gui-export-replace-body = La aplicación volverá a convertir el archivo { $format } y sustituirá todo el contenido del documento original de Google. Las personas que tengan acceso al documento también verán el cambio. Es posible que se pierdan parte del formato o algunas funciones.
gui-accounts-title = Cuentas
gui-no-accounts-title = No hay cuentas
gui-no-accounts-description = Las cuentas de Google vinculadas aparecerán aquí.
gui-load-error-title = No se pudieron cargar las cuentas
gui-remove-account = Desvincular cuenta
gui-remove-confirm-title = ¿Desvincular { $email }?
gui-remove-confirm-body = La cuenta dejará de sincronizarse. Los archivos que ya están en este equipo se conservan.
gui-cancel = Cancelar
gui-remove = Desvincular
gui-add-account = Añadir cuenta
gui-add-waiting-title = Iniciar sesión con Google
gui-add-waiting-body = Continúa en tu navegador. Si no se abrió, usa el enlace de abajo.
gui-open-browser = Abrir página de inicio de sesión
gui-quota-loading = Comprobando almacenamiento…
gui-quota-error = No se pudo comprobar el almacenamiento
gui-main-menu = Menú principal
gui-preferences = Preferencias
gui-about = Acerca de Revolution Drive
gui-quit = Salir
gui-about-comments = Cliente independiente de Google Drive para Linux con configuración local de OAuth. Usa solo datos de prueba desechables.
gui-about-contributors = Colaboradores de Revolution Drive
gui-storage = Almacenamiento
gui-sync-group = Sincronización
gui-folders = Carpetas para sincronizar
gui-folders-count = { $count ->
    [0] Nada seleccionado
    [one] 1 carpeta seleccionada
   *[other] { $count } carpetas seleccionadas
}
gui-folders-description = Todo lo que esté dentro de una carpeta seleccionada se descarga en este equipo.
gui-folders-inherited = Sincronizada porque una carpeta superior está seleccionada.
gui-no-subfolders = No hay subcarpetas
gui-sync-now = Sincronizar ahora
gui-sync-never = Aún no sincronizado en esta sesión
gui-syncing = Sincronizando…
gui-report-conflicts = { $count ->
    [one] 1 elemento necesita atención
   *[other] { $count } elementos necesitan atención
}
gui-report-copies = { $count ->
    [one] 1 archivo cambió en ambos lados y se conservó como copia en conflicto
   *[other] { $count } archivos cambiaron en ambos lados y se conservaron como copias en conflicto
}
gui-report-failures = { $count ->
    [one] 1 elemento falló
   *[other] { $count } elementos fallaron
}
gui-report-skipped = { $count ->
    [one] 1 elemento omitido
   *[other] { $count } elementos omitidos
}
gui-skipped-shortcut = Acceso directo de Drive
gui-skipped-locked = El propietario no permite descargarlo
gui-open-folder = Abrir carpeta
gui-sync-root = Carpeta de sincronización
gui-sync-root-change = Cambiar…
gui-sync-root-note = Cada cuenta tiene su propia carpeta dentro de ella. Al cambiarla, los archivos sincronizados se mueven.
gui-deselect-title = Excluir la carpeta «{ $name }» de la sincronización
gui-deselect-body = La exclusión de carpetas de la sincronización está desactivada en esta versión. Los archivos de este equipo y de Google Drive no cambiarán.
gui-deselect-keep = Opción no disponible
gui-deselect-remove = Eliminación no disponible
gui-deselect-removed = { $removed ->
    [one] 1 elemento eliminado de este equipo
   *[other] { $removed } elementos eliminados de este equipo
}
gui-deselect-kept = { $count ->
    [one] 1 archivo conservado porque cambió en este equipo
   *[other] { $count } archivos conservados porque cambiaron en este equipo
}
gui-deselect-kept-files = Carpeta deseleccionada. Sus archivos se conservaron y ya no se actualizarán.
gui-background-group = Segundo plano
gui-autostart = Iniciar con la sesión
gui-autostart-subtitle = Mantener los archivos sincronizados desde la bandeja del sistema, sin abrir la ventana
gui-autostart-reason = Mantener tu Google Drive sincronizado desde que inicias sesión
gui-autostart-failed = No se pudo cambiar el inicio con la sesión: { $details }
gui-host-elsewhere = Otro proceso de Revolution Drive (como "revolution-drive daemon") ya está sincronizando en segundo plano.
tray-open = Abrir Revolution Drive
tray-sync-now = Sincronizar ahora
tray-pause = Pausar sincronización
tray-resume = Reanudar sincronización
tray-quit = Salir
gui-deletions-title = { $count } archivos eliminados en este equipo
gui-deletions-body = ¿Enviarlos también a la papelera de Google Drive, donde pueden restaurarse durante 30 días? ¿O volver a descargarlos?
gui-deletions-restore = Restaurar archivos
gui-deletions-trash = Mover a la papelera
gui-sync-title = Sincronización
gui-shared-drives = Unidades compartidas
gui-shared-drives-description = Unidades que tu equipo u organización comparte contigo.
gui-notifications = Notificaciones
gui-notifications-subtitle = Avisarme de conflictos y problemas de sincronización
gui-trash = Papelera de Google Drive
gui-trash-subtitle = Restaurar elementos eliminados en los últimos 30 días
gui-trash-empty-title = La papelera está vacía
gui-trash-empty-description = Los elementos eliminados de Google Drive se quedan aquí 30 días.
gui-trash-restore = Restaurar
gui-trash-entry = En { $location }
gui-trash-entry-dated = En { $location } · eliminado el { $date }
gui-mode = Modo
gui-mode-mirror = Reflejar carpetas seleccionadas
gui-mode-stream = Transmitir todo el Drive
gui-mode-mirror-subtitle = Las carpetas elegidas se copian a este equipo y funcionan sin conexión
gui-mode-stream-subtitle = Se muestra todo; los archivos se descargan al abrirlos
gui-mode-stream-title = ¿Transmitir todo el Drive?
gui-mode-stream-body = La carpeta de la cuenta mostrará todo tu Google Drive, descargando los archivos solo cuando se abran. Las copias descargadas se eliminan de este equipo (siguen en Google Drive y vuelven a aparecer en la carpeta). Los archivos que solo existen en este equipo se mueven a una carpeta aparte, nunca se eliminan.
gui-mode-stream-action = Transmitir
gui-mode-mirror-title = ¿Reflejar carpetas seleccionadas?
gui-mode-mirror-body = La carpeta de la cuenta guardará copias de las carpetas que elijas, sincronizadas y disponibles sin conexión. Elígelas en Carpetas para sincronizar.
gui-mode-mirror-action = Reflejar
gui-mode-switched = Modo cambiado.
gui-offline = Disponible sin conexión
gui-offline-subtitle = Archivos y carpetas conservados en este equipo, para usarlos sin internet
gui-offline-description = Se descargan por completo y se mantienen actualizados. Lo demás solo se descarga al abrirlo.
gui-offline-empty = Nada todavía. Añade archivos o carpetas con los botones de arriba.
gui-offline-add-file = Añadir un archivo
gui-offline-add-folder = Añadir una carpeta
gui-offline-remove = Dejar de conservar sin conexión
gui-cache-group = Archivos Transmitidos
gui-cache-description = Las cuentas en modo Transmitir guardan en caché lo que abres, para que se abra más rápido la próxima vez.
gui-cache-usage = Espacio en Uso
gui-cache-calculating = Calculando…
gui-cache-limit = Límite de la Caché
gui-cache-limit-subtitle = Por encima, se elimina el contenido más antiguo; los archivos sin conexión no cuentan
gui-cache-clear = Vaciar Caché
gui-cache-clear-subtitle = Libera el espacio; los archivos sin conexión se conservan
gui-cache-clear-action = Vaciar
gui-cache-clear-title = ¿Vaciar la caché?
gui-cache-clear-body = El contenido descargado se elimina de este equipo, excepto los archivos disponibles sin conexión. Nada cambia en Google Drive; los archivos se descargan de nuevo al abrirlos.

## Errors

error-account-not-found = No hay ninguna cuenta con el correo { $email }.
error-invalid-email = Dirección de correo no válida: { $email }
error-storage = No se pudo acceder a los datos almacenados: { $details }
error-no-config-dir = No se pudo determinar el directorio de configuración (¿está definido $HOME?).
error-missing-credentials = No hay credenciales guardadas para { $email }. Vuelve a añadir la cuenta.
error-auth = Error de autorización. Comprueba la conexión e inténtalo de nuevo. Si se revocó el acceso, vuelve a vincular la cuenta.
error-credentials = No se pudo acceder al llavero del sistema: { $details }
error-drive = Falló la solicitud a Google Drive: { $details }
error-oauth-client-missing = Importa un cliente de escritorio con account import o selecciona un perfil con account add --profile.
error-invalid-sync-root = Elige una ruta absoluta sin enlaces simbólicos y separada de los datos privados de la aplicación. { $path }
error-not-a-folder = No es una carpeta: { $id }
error-sync-in-progress = Esta cuenta ya se está sincronizando, en este u otro proceso de Revolution Drive.
error-dbus = No se pudo usar el bus de la sesión (D-Bus): { $details }
error-local-folder-missing = No se encuentra la carpeta sincronizada { $path } (¿un disco desmontado?). No se cambió nada en Google Drive; la sincronización sigue cuando vuelva la carpeta.
error-mass-deletion = Se eliminaron { $count } archivos en este equipo. Confirma antes de que vayan a la papelera de Google Drive, o restáuralos.
error-folder-exists = Ya existe una carpeta en { $path }. Elige otra ubicación, o mueve o elimina esa carpeta primero.
error-mount = No se pudo mostrar Google Drive en { $path }: { $details }
error-pending-uploads = { $count ->
    [one] 1 archivo guardado en la carpeta transmitida aún no está en Google Drive. Vuelve a intentarlo cuando se haya subido.
   *[other] { $count } archivos guardados en la carpeta transmitida aún no están en Google Drive. Vuelve a intentarlo cuando se hayan subido.
}
error-mount-not-empty = La carpeta { $path } no está vacía, así que el Google Drive transmitido no se puede mostrar allí. Mueve su contenido a otro lugar.

# First-run accessibility labels for installed application checks.
gui-oauth-setup-title = Configurar el inicio de sesión de Google
gui-language-label = Idioma
gui-language-system = Idioma del sistema
gui-language-name = Español
gui-apply = Aplicar
gui-oauth-setup-body = Pulsa + para importar el archivo JSON de un cliente OAuth de escritorio o introducir sus datos. Escribe la contraseña de Google solo en el sitio web de Google en el navegador.
gui-oauth-saved = Usar perfil guardado
gui-oauth-custom = Guardar cliente y continuar
gui-oauth-import = Importar JSON
gui-oauth-client-id = ID de cliente OAuth
gui-oauth-client-secret = Secreto del cliente OAuth
gui-keyring-title = Almacenamiento seguro no disponible
gui-keyring-body = Desbloquea el llavero del sistema e inténtalo de nuevo. El acceso está en pausa hasta que esté disponible.
gui-retry = Reintentar
cli-oauth-import = Guardar un cliente OAuth de escritorio desde JSON o introducir los dos valores en un terminal privado
cli-oauth-forget = Eliminar un perfil local de cliente OAuth sin usar
error-oauth-remove = No se pudo eliminar el perfil. Comprueba el llavero y desconecta primero las cuentas vinculadas.
error-oauth-input = Cliente de escritorio no válido. Comprueba el JSON o introduce ambos valores en un terminal o en la aplicación.
oauth-input-guidance = Importa un cliente OAuth de escritorio o introduce sus datos. Escribe tu contraseña de Google solo en el sitio web de Google en tu navegador.
error-isolation = Comprueba la cuenta, las carpetas montadas y la selección sin conexión. Vuelve a intentarlo cuando terminen los demás cambios.
error-vault-durability = El cambio de credenciales está activo. Podría perderse si el sistema falla. Comprueba el perfil y la cuenta antes de volver a intentarlo.

# Safety review actions. Keep the desktop notification free of private details.
mass-notification = Se ha detectado actividad inusual en los archivos. La sincronización está en pausa en todas las cuentas.
mass-details = Mostrar detalles de los cambios
mass-close = Cerrar la aplicación
mass-approve = Tengo la situación bajo control
recovery-paused = Base de datos restaurada. La sincronización seguirá en pausa hasta que revises y apruebes el informe actual, aunque no haya diferencias.
recovery-keep = Mantener en pausa
recovery-approve = Aprobar y reanudar la sincronización
history-privacy = Revolution Drive guarda los archivos y sus metadatos en el archivo histórico sin cifrarlos.
history-restore = Restaurar como versión nueva y sincronizar
history-copy = Restaurar como archivo independiente. Se subirá la copia si está en una carpeta sincronizada.
history-save = Guardar como. El archivo se subirá si lo guardas en una carpeta sincronizada.
space-shortfall = Se necesitan { $required }. Hay { $available } disponibles. Libera { $missing } más. El archivo actual no ha cambiado.
mass-count =
    { $count ->
        [one] { $count } archivo
       *[other] { $count } archivos
    }

recovery-blocked = La sincronización está en pausa. Comprueba el almacenamiento local privado, la compatibilidad de las bases de datos y la recuperación. Conserva todas las bases de datos y los archivos pendientes.

profile-create = Crear un perfil local nuevo
profile-needed = Para una instalación nueva, crea aquí un perfil local o ejecuta revolution-drive initialize. Si ya usaste esta instalación, detente y comprueba la ubicación de los datos.
backup-failed = No se pudo crear la copia de la base de datos. Conserva las copias existentes y comprueba el almacenamiento local.

analysis-run = Ejecutar el análisis de recuperación
analysis-incomplete = El análisis está incompleto o desactualizado. La sincronización sigue en pausa. Comprueba el acceso y repite el análisis.
analysis-report = Incidente { $incident }, revisión { $revision }. Copia del { $date }. Copias rechazadas { $rejected }. Cuentas { $accounts }. Registros verificados { $verified }. Diferencias o comprobaciones pendientes { $differences }. Sincronización en pausa.
analysis-prompt = Escribe APPROVE para aprobar el informe y permitir la sincronización tras una nueva comprobación. Pulsa Intro para mantener la pausa.

reconstruct-start = Volver a configurar las cuentas
reconstruct-needed = Elige una carpeta de sincronización nueva y vacía. Los archivos anteriores y cambios sin enviar se conservarán en su ubicación original.
setup-missing = Faltan la base de sincronización y sus copias.
setup-rejected = Falta la base de sincronización. Ninguna copia pasó la verificación.
setup-damaged = La base de sincronización está dañada. No hay copias válidas.
setup-retry = Reintentar detección
setup-folder = Ruta completa de una carpeta nueva y vacía
setup-invalid = Comprueba las cuentas y la carpeta. Elige un lugar accesible y vacío fuera de las carpetas anteriores y los datos de la aplicación.
setup-summary = Confirma cada ubicación anterior y nueva. En configuraciones antiguas puede faltar la identidad de la carpeta original. Elige una carpeta nueva y vacía. El trabajo pendiente se conserva en el perfil anterior. Las descargas empezarán tras seleccionar carpetas.
setup-confirm = Escribe SETUP para confirmar esta cuenta.
setup-apply = Confirmar nuevas ubicaciones
setup-done = Configuración guardada. Vuelve a abrir la aplicación y elige carpetas para cada cuenta.
review-count = Bloqueos pendientes { $count }
review-select = Seleccionar archivos visibles
review-sort = Invertir orden de cuentas y rutas
review-local = Usar local
review-drive = Usar Drive
review-both = Conservar ambas
review-later = Más tarde
review-preview = Compatibles { $apply } · Omitidos por seguridad { $skip }
review-save = Guardar estas decisiones
review-queued = Esta edición local está en cola. La subida aún no ha comenzado.
review-queued-local = Tras la aprobación se guardará una copia privada de la versión de Drive. La actualización en cola sustituirá esa versión para todos los colaboradores.
review-queued-drive = La aprobación cancela la subida en cola. Se guardará la edición local en una copia privada de recuperación antes de descargar la versión de Drive.
review-queued-both = La aprobación cancela la actualización en cola. Drive conserva el original. Se guardará una copia privada de la edición y se subirá otro archivo con el siguiente nombre. Los colaboradores podrán verlo.
review-queued-later = La edición seguirá en cola. La recuperación y la sincronización seguirán en pausa.
review-local-body = El archivo local sustituirá al de Drive para todos tras guardar una copia protegida.
review-drive-body = Descargar la versión de Drive. Los cambios locales se conservan en una copia privada.
review-both-body = Drive conserva el nombre. La edición local se sincronizará con el nombre siguiente y puede ser visible para colaboradores. También se guardará una copia privada de tus cambios.
problems-title = Problemas
problem-retry = Reintentar transferencia
problem-retry-all = Reintentar todas las transferencias permitidas
problem-stale = El problema no está disponible o ha cambiado. Consulta los problemas actuales.
problem-empty = No hay problemas actuales
problem-queued = En cola para verificar en la próxima sincronización permitida.
problem-unconfirmed = No se pudo confirmar la subida
problem-allocation = No se pudieron reservar identificadores en Drive. Los archivos siguen en el dispositivo. Comprueba el acceso y vuelve a intentarlo tras el plazo del proveedor.
problem-failed = Error de subida
problem-wait = Subida pendiente
problem-rounds = Envíos { $writes } · Comprobaciones { $checks } · Último intento { $time } · Próximo intento a partir de { $next }
problem-permissions = Comprueba el acceso y el espacio disponible antes de reintentar.
problem-verify = Resultado desconocido. Conserva ambas versiones. El reintento verifica la transferencia original sin repetir el envío.
problem-rejected = El servicio rechazó la solicitud. Reintenta tras la espera.
problem-offline = Comprueba la conexión
problem-conflict = Revisa los conflictos antes de continuar
problem-download = Comprueba la descarga y el espacio disponible
problem-signin = Comprueba la sesión y desbloquea el llavero
problem-storage = Comprueba el espacio, los permisos y las copias de seguridad
problem-technical = Mostrar detalles técnicos
problem-copy = Copiar error sin datos privados
tray-active = Sincronizando
reminder-label = Recordatorios de problemas
reminder-auto = Automático
reminder-5 = Cada 5 minutos
reminder-15 = Cada 15 minutos
reminder-30 = Cada 30 minutos
reminder-60 = Cada 60 minutos
reminder-once = Solo la primera notificación
review-accounts = Todas las cuentas
review-types = Todas las diferencias
review-competing = Ambas versiones
review-local-only = Solo local
review-drive-only = Solo en Drive
review-pending = Operaciones pendientes
review-identity = No se han verificado el elemento original y ambas versiones. Conserva todas las copias y revisa el acceso. Después, vuelve a comparar o busca otra copia de seguridad.
review-generation = La copia puede omitir operaciones recientes. Conserva los datos y busca una copia verificada más reciente.
review-operation = Hay una operación o un conflicto sin confirmar. Guarda los datos pendientes.
review-access = Comprueba la carpeta local, el montaje y los permisos de lectura. Vuelve a comparar.
review-provider = Drive no pudo verificar los archivos actuales. Comprueba la conexión y los permisos. Vuelve a comparar.
review-changed = El perfil o la selección ha cambiado. Comprueba las cuentas y vuelve a comparar.
review-owner = La cuenta original no está disponible. Comprueba las cuentas y el acceso.
# Frozen observation counts. Each rule shows distinct files / threshold and its own window.
mass-total = Archivos distintos observados en los { $seconds } s anteriores a la pausa — { $files }.
mass-breakdown = Añadidos { $add } · Contenido modificado o sustituido { $replace } · Eliminados { $remove } · Renombrados { $rename } · Extensión modificada { $extension } · Solo movidos { $move }. Un archivo puede figurar en varias categorías. Cambiar la extensión también cuenta como cambio de nombre. Conserva los archivos pendientes y revisa todos los dispositivos antes de reanudar.
mass-held = La sincronización está en pausa en todas las cuentas.
problem-deletions = Revisa las eliminaciones locales antes de continuar.
mass-detected = El intervalo indica cuándo se detectaron los cambios. Se desconoce cuándo se hicieron las modificaciones.
mass-limited = Faltan algunos detalles. La sincronización de todas las cuentas sigue en pausa.
mass-scope = Detección el { $when } · Cuentas afectadas { $accounts }
mass-incoming = De Drive a este dispositivo
mass-outgoing = De este dispositivo a Drive
mass-revision = Revisión del incidente { $revision } · Carpetas afectadas { $folders }
mass-unavailable = La sincronización está en pausa en todas las cuentas. Los datos guardados no permiten confirmar la cantidad de archivos ni la causa de la pausa. Conserva los archivos pendientes y revisa todos los dispositivos.
mass-all = Todos los cambios
mass-content = Cambios de contenido
mass-deletions = Eliminaciones
mass-renames = Cambios de nombre
mass-extensions = Cambios de extensión
mass-trigger = Causa de la pausa — { $name } · { $count } / { $threshold } en { $seconds } s
mass-rule = Por debajo del umbral — { $name } · { $count } / { $threshold } en { $seconds } s
problem-schedule = Solicitudes a Drive en pausa
problem-schedule-detail = No se puede comprobar la espera hasta la siguiente solicitud. Conserva los archivos del perfil y pide ayuda para revisar la programación. Abrir este mensaje no reanuda las solicitudes.
problem-mount = No se pudo iniciar Stream. Comprueba la carpeta de montaje y la caché privada.
setup-protected = Los datos pendientes se conservan en el perfil anterior. Solo se muestran entradas verificadas de Stream. Puede haber otros archivos que recuperar.
setup-inspect = Ver archivos pendientes de Stream

## Diagnostics and recovery review
diag-title = Diagnóstico
diag-advanced = Avanzado
diag-status = Estado de la aplicación
diag-activity = Historial de actividad
diag-databases = Bases de datos
diag-backups = Copias de seguridad
diag-journal = Diario de operaciones
diag-report = Informe de diagnóstico
diag-check = Volver a comprobar la integridad
diag-checked = Última comprobación
diag-stable = Estado local verificado. Consulta el historial para ver los cambios y Problemas para comprobar el acceso.
diag-limited = Algunas comprobaciones no están disponibles. Revisa el almacenamiento y vuelve a intentarlo. No se autoriza la sincronización.
diag-verified = Verificada
diag-unavailable = No disponible
diag-state = Registros y operaciones pendientes
diag-index = Índice de navegación de Stream
diag-versions = Índice de versiones
diag-automatic = Revolution Drive guarda puntos de recuperación automáticamente. Elige una copia verificada para revisar los cambios antes de reanudar la sincronización.
diag-point = Punto de recuperación automático
diag-audit = Última comprobación completa del registro
diag-active = Datos activos del registro
diag-snapshot-size = Copias de las bases de datos
diag-incident-files = Archivos de incidentes de recuperación
diag-incident-allocated = Espacio en disco de los archivos de recuperación
diag-reserved-here = Espacio reservado para esta instalación
diag-space-shortfall = Espacio adicional necesario para la mayor operación en espera
diag-reserved-volume = Total reservado en este volumen, incluida esta instalación
diag-allocated = Espacio en disco de las copias y el registro
diag-wal = Registro de escritura de la base de datos
diag-growth = El espacio de recuperación aumenta de forma inesperada. Comprueba las copias incompletas y el espacio disponible.
diag-retention-waiting = Se guardan copias adicionales mientras las necesite un lector o un punto de restauración, o hasta que termine el mantenimiento.
diag-pinned = Los cambios pendientes aún necesitan el historial anterior. Se han conservado los datos protegidos.
diag-hourly = Cada hora
diag-daily = Diaria
diag-pre-migration = Antes de actualizar
diag-pre-recovery = Antes de recuperar
diag-copies = Copias verificadas { $valid } · Rechazadas por identidad o integridad { $bad }
diag-restore = Restaurar de forma aislada
diag-restore-body = Se conservará el original. La sincronización se pausará hasta comparar y aprobar de nuevo. Cierra los demás clientes.
diag-done = Vuelve a comprobar para ver el nuevo estado.
diag-rescan = Buscar copias más recientes
diag-interval = Intervalo verificado { $start } – { $end } · { $size } B. Las copias y las tareas pendientes protegen los registros anteriores.
diag-technical = Detalles técnicos
diag-reveal = Verificar el acceso y mostrar nombres locales
diag-search = Buscar actividad
diag-date = Fecha u hora
diag-action = Acción
diag-result = Resultado
diag-next = Página siguiente
diag-prev = Página anterior
diag-empty = No hay coincidencias en el historial disponible.
diag-hour = Última hora
diag-day = Últimas 24 horas
diag-week = Últimos 7 días
diag-custom = Intervalo personalizado
diag-from = Desde, p. ej. 2026-01-01T10:00:00Z
diag-until = Hasta (sin incluir), p. ej. 2026-01-01T12:00:00+01:00
diag-preview = Vista previa de ambos archivos
diag-save = Guardar ZIP local
diag-saved = ZIP guardado localmente.
diag-total = Cambios registrados en este período { $count }
diag-partial = Cobertura parcial. Pueden faltar eventos anteriores, versiones del sistema y comprobaciones no disponibles.
diag-private = Sin nombres, rutas ni registros sin procesar. Elige un archivo nuevo fuera de las carpetas gestionadas. No se envía nada. Tú decides si lo compartes.
diag-failed = Revisa fechas, espacio y acceso. Actualiza la vista previa y elige otro archivo local.
diag-ack = He revisado el resumen final
diag-ack-cli = Escribe REVIEW tras revisar el resumen actual.
diag-held = Aprobar la recuperación y mantener la pausa
diag-require = Guarda todas las decisiones y revisa el resumen final. Las demás pausas se mantienen.
diag-skipped = Excluido de esta decisión
diag-cursor = Comprobación en segundo plano
diag-name = Nombre de Stream
diag-mapping = Asociación de archivo
diag-operation = Operación de archivo
diag-upload = Subida
diag-download = Descarga
diag-trash = Mover a la papelera
diag-conflict = Conflicto
diag-queued = En cola
diag-sending = En curso
diag-uncertain = Resultado desconocido
diag-confirmed = Confirmada
diag-preserved = Conservado
diag-retry = Reintento pendiente
diag-recorded = Registrado
diag-blocked = Bloqueado
diag-class-manual = Manual
diag-reopen = La sincronización está en pausa. Cierra todos los clientes de Revolution Drive y vuelve a abrir la aplicación para revisar esta copia.
diag-recovered-creates = Operaciones de Drive verificadas tras perder la respuesta · { $count }
diag-recovered = Transacciones verificadas desde la copia { $count }
diag-approved = Recuperación aprobada. La sincronización sigue en pausa.
diag-gap = No se puede verificar el intervalo { $start } – { $end }. Mantén la pausa. Comprueba el almacenamiento y busca una copia verificada más reciente.
diag-coverage = Historial disponible · { $dates }
diag-advice = Comprueba el almacenamiento y el acceso a las cuentas en Problemas. Revisa la recuperación antes de reanudar.

temporary-title = Sincronizar archivos temporales
temporary-help = Se aplica a todas las cuentas. Aplica los cambios abajo. Los documentos terminados se sincronizan incluso con esta opción desactivada. Al activarla, podrías compartir archivos sin terminar y al borrar una copia sincronizada podrías mover el archivo a la papelera de Drive. Desactivarla conserva las copias existentes.
temporary-patterns = Nombres temporales, un patrón por línea. Por ejemplo, *.tmp coincide con los nombres que terminan en .tmp. Usa ? para un carácter y * para cualquier cantidad. Se distinguen mayúsculas y minúsculas.
temporary-reset = Restaurar valores iniciales
temporary-invalid = Usa hasta 64 patrones de 255 bytes como máximo cada uno. Elimina las líneas vacías, rutas, caracteres de control y patrones que solo contengan comodines.
temporary-saved = Preferencias de archivos temporales guardadas.
temporary-failed = No se pudo guardar. Espera a que termine la sincronización y vuelve a abrir los ajustes.
review-search = Buscar archivos y cuentas
diag-protection-deferred = No hay suficiente espacio libre para continuar. Libera espacio en la unidad afectada. Revolution Drive volverá a comprobarlo automáticamente.
diag-protection-held = No se pudo verificar la protección. Los cambios están en pausa. Comprueba el espacio libre y el informe de recuperación. Cierra todos los clientes y reinicia para volver a verificar.
diag-protection-check = Abre el diagnóstico y comprueba la protección automática.
diag-interrupted-trial = Quedan archivos de una prueba de migración o recuperación. Consérvalos para su análisis y vuelve a comprobarlo.
diag-incomplete-copy = Una copia incompleta impide limpiar el historial. Restaura los archivos que faltan y vuelve a comprobarlo.
diag-before-repair = Antes de la reparación
diag-epoch = Generación del registro
diag-archive-chain = Historial archivado
diag-copy-chain = Historial desde esta copia
diag-broken-chain = Error de verificación
problem-parent-access = Drive no pudo confirmar el permiso para añadir elementos a una carpeta. Comprueba el acceso y vuelve a intentarlo después del tiempo de espera.
