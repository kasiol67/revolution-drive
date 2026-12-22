### Revolution Drive · Polish interface examples
### A subset of the Polish catalog. Merge by ID. Never overwrite a full catalog.
### The comments describe context for translators.

## Navigation and activity

# Accessible name of the + button in the account switcher.
gui-add-account = Dodaj konto
gui-activity = Aktywność
gui-problems = Problemy
gui-open-folder = Otwórz folder
tray-pause = Wstrzymaj synchronizację
tray-resume = Wznów synchronizację

# $count is a nonnegative integer. Use a number, not a formatted string.
gui-files-left = { $count ->
    [one] Pozostał { $count } plik
    [few] Pozostały { $count } pliki
    [many] Pozostało { $count } plików
   *[other] Pozostało { $count } pliku
}

## Account setup

# Shown when no local OAuth profile exists.
gui-oauth-setup-title = Skonfiguruj logowanie do Google
gui-oauth-setup-body = Zaimportuj plik JSON klienta OAuth lub wpisz dane ręcznie. Hasło podasz wyłącznie w przeglądarce na stronie Google.
# A saved OAuth client configuration never includes another account’s session.
gui-oauth-saved = Użyj zapisanej konfiguracji na tym komputerze
gui-oauth-custom = Własny klient OAuth
gui-oauth-import = Zaimportuj plik JSON
gui-oauth-client-id = Identyfikator klienta
gui-oauth-client-secret = Klucz tajny klienta
gui-keyring-title = Odblokuj magazyn kluczy
gui-keyring-body = Nie możemy bezpiecznie zapisać danych logowania. Odblokuj magazyn kluczy i spróbuj ponownie.
gui-retry = Spróbuj ponownie
gui-cancel = Anuluj

## Conflicts between two edits to a regular file

# Inspect one version without resolving the conflict.
gui-version-open = Otwórz
gui-conflict-both = Zachowaj obie
gui-conflict-both-body = Wersja z Dysku Google zachowa obecną nazwę. Wersję z komputera zapiszemy pod nową nazwą i prześlemy na Dysk Google. Obie wersje będą dostępne na komputerze i w chmurze.
gui-conflict-later = Zdecyduj później
gui-conflict-later-body = Obie wersje pozostaną bez zmian. Wstrzymamy synchronizację tego pliku do czasu Twojej decyzji. Pozostałe pliki będą synchronizowane.
gui-conflict-shared = Osoby z dostępem do udostępnionego folderu mogą zobaczyć nową kopię.

# Proposed actions only. The presence of these messages does not enable them.
gui-conflict-local = Użyj wersji z komputera
gui-conflict-local-body = Zawartość pliku na Dysku Google zostanie zastąpiona wersją z tego komputera. Zmiana pojawi się także na innych synchronizowanych urządzeniach.
gui-conflict-drive = Użyj wersji z Dysku Google
gui-conflict-drive-body = Pobierzemy wersję z chmury w miejsce lokalnego pliku. Twoje lokalne zmiany nie zostaną wysłane na Dysk Google.

## Compact view and Mirror folder selection

tray-details = Pokaż szczegóły
# Only after Drive confirms that the item is in Trash.
gui-trashed = Przeniesiono do kosza
gui-apply = Zastosuj
# $name is the actual folder name. Exclusion never changes Drive.
gui-deselect-title = Wykluczenie folderu „{ $name }”
gui-deselect-body = Po zastosowaniu zmian zsynchronizowane kopie tego folderu zostaną usunięte z komputera. Pliki na Dysku Google pozostaną bez zmian. Niewysłane zmiany zabezpieczymy i pokażemy w sekcji „Problemy”.

## Google document exports

gui-preferences = Ustawienia
gui-settings-account = Konto
gui-settings-google-documents = Dokumenty Google
gui-export-question = Co zrobić po edycji przekonwertowanego pliku?
gui-export-disabled = Włącz konwersję dokumentów, aby wybrać sposób synchronizowania zmian.
# $format is the actual export format, such as DOCX, XLSX or PPTX.
gui-export-new = Prześlij jako nowy plik { $format }
gui-export-new-body = Na Dysku Google powstanie osobny plik { $format }. Oryginalny dokument Google pozostanie bez zmian. Obie wersje będą od siebie niezależne.
gui-export-replace = Zastąp treść dokumentu Google
gui-export-replace-body = Aplikacja przekonwertuje { $format } z powrotem i zastąpi całą treść oryginalnego dokumentu Google. Zmianę zobaczą także osoby, którym go udostępniono. Część formatowania lub funkcji może zostać utracona.

## Language preferences

gui-settings-general = Ogólne
gui-language-label = Język
# First option in the selector. Clear the override and follow the system locale.
gui-language-system = Domyślny język systemu
gui-language-scope = Wybrany język będzie używany na wszystkich kontach na tym komputerze.
gui-language-restart = Uruchom ponownie Revolution Drive, aby zmienić język.
# The action stays disabled when its consequences cannot be displayed.
gui-warning-unavailable = Ta czynność jest niedostępna, ponieważ nie udało się wyświetlić informacji o jej skutkach.
