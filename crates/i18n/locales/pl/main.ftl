app-name = Revolution Drive
desktop-comment = Klient Dysku Google w wersji rozwojowej
desktop-description = Niezależny klient Dysku Google dla Linuksa z lokalną konfiguracją OAuth. Używaj tylko tymczasowych danych testowych.

## Shared

# Used to format sizes such as "1.5 GB".
decimal-separator = ,
account-removed = Odłączono konto { $email }. Pliki lokalne pozostały na komputerze.
account-added = Połączono konto { $email }.
quota-used = Zajęte miejsce: { $used } z { $total } (wolne: { $free })
quota-used-unlimited = Zajęte miejsce: { $used }
auth-callback-success = Wróć do Revolution Drive, aby sprawdzić wynik logowania. Możesz zamknąć tę kartę.
auth-callback-failure = Nie ukończono logowania. Wróć do aplikacji Revolution Drive i spróbuj ponownie.

# Folders created inside each account folder. Chosen once, on first use.
folder-my-drive = Mój dysk
folder-shared-drives = Dyski współdzielone
sync-progress = Pliki: { $done } z { $total }, dane: { $bytes_done } z { $bytes_total }
sync-part-downloaded = { $count ->
    [one] pobrano 1 plik ({ $bytes })
    [few] pobrano { $count } pliki ({ $bytes })
   *[many] pobrano { $count } plików ({ $bytes })
}
sync-part-uploaded = { $count ->
    [one] przesłano 1 plik ({ $bytes })
    [few] przesłano { $count } pliki ({ $bytes })
   *[many] przesłano { $count } plików ({ $bytes })
}
sync-part-moved = { $count ->
    [one] przeniesiono 1 element
    [few] przeniesiono { $count } elementy
   *[many] przeniesiono { $count } elementów
}
sync-part-removed = { $count ->
    [one] usunięto z komputera 1 element
    [few] usunięto z komputera { $count } elementy
   *[many] usunięto z komputera { $count } elementów
}
sync-part-trashed = { $count ->
    [one] przeniesiono do kosza na Dysku Google 1 element
    [few] przeniesiono do kosza na Dysku Google { $count } elementy
   *[many] przeniesiono do kosza na Dysku Google { $count } elementów
}
sync-part-copies = { $count ->
    [one] 1 kopia z powodu konfliktu
    [few] { $count } kopie z powodu konfliktu
   *[many] { $count } kopii z powodu konfliktu
}
sync-part-delayed = Operacje oczekujące na upływ opóźnienia bezpieczeństwa: { $count }
sync-part-nothing = bez zmian
sync-conflict-copy = Zmieniono plik na komputerze i na Dysku Google. Twoją wersję zapisano jako { $path }
conflict-type-clash = Pozostawiono bez zmian, bo plik i folder mają tę samą nazwę
conflict-read-only = Zmiany pozostaną na komputerze, bo nie masz uprawnień do edycji tego pliku na Dysku Google
conflict-local-version = Nie udało się potwierdzić zgodności kopii lokalnej. Obie wersje zostały zachowane. Sprawdź je przed synchronizacją tego elementu.
conflict-remote-deletion = Brakuje oryginału na Dysku Google. Kopia lokalna jest bezpieczna. Sprawdź konflikt przed wysłaniem pliku.
conflict-deletion-unconfirmed = Brakuje lokalnego elementu. Sprawdź jego pierwotne położenie przed przeniesieniem go do Kosza na Dysku Google.
conflict-cannot-delete = Przywrócono element, bo nie masz uprawnień do usunięcia go z Dysku Google
sync-started = { $email }: synchronizowanie…
# Inserted in file names, e.g. "report (conflict copy 2026-10-23 14-30).pdf".
conflict-copy-label = kopia z powodu konfliktu { $date }
sync-conflict = Zachowano wersję zmienioną na tym komputerze: { $path }
sync-skipped-shortcut = Pominięto skrót na Dysku Google: { $path }
sync-skipped-locked = Pominięto, bo właściciel nie zezwala na pobieranie: { $path }
sync-failed = Niepowodzenie: { $path }: { $error }

status-up-to-date = Wszystko aktualne
status-checked-ago = { $minutes ->
    [0] sprawdzono przed chwilą
    [one] sprawdzono minutę temu
    [few] sprawdzono { $minutes } minuty temu
   *[many] sprawdzono { $minutes } minut temu
}
status-starting = Uruchamianie…
status-checking = Sprawdzanie konta { $email }…
status-syncing = Synchronizowanie konta { $email }. Pliki: { $done } z { $total }
status-paused = Synchronizacja wstrzymana
status-problem = Problem z kontem { $email }: { $message }

notify-conflict-title = { $count ->
    [one] Zmieniono plik w dwóch miejscach
    [few] Zmieniono { $count } pliki w dwóch miejscach
   *[many] Zmieniono { $count } plików w dwóch miejscach
}
notify-attention-title = { $count ->
    [one] 1 element wymaga uwagi
    [few] { $count } elementy wymagają uwagi
   *[many] { $count } elementów wymaga uwagi
}
notify-problem-title = Nie udało się zsynchronizować konta { $email }
notify-mount-failed-title = Nie udało się otworzyć folderu Dysku Google dla konta { $email }
notify-upload-failed-title = Nie udało się jeszcze przesłać pliku „{ $name }”
notify-and-more = { $list } i jeszcze { $count }
notify-open = Otwórz
notify-background-title = Revolution Drive nadal synchronizuje pliki
notify-background-body = Otwórz Revolution Drive ponownie z listy aplikacji. Aby zatrzymać synchronizację, wybierz „Zakończ” w menu.

# strftime syntax: https://docs.rs/jiff/latest/jiff/fmt/strtime/
date-format = %d.%m.%Y %H:%M
trash-restored = Przywrócono „{ $name }” do lokalizacji { $location }.
trash-restored-unknown = Przywrócono „{ $name }”.
trash-location-unknown = folder, do którego nie masz już dostępu

stream-pending = { $count ->
    [one] Na Dysku Google brakuje 1 zapisanego wcześniej pliku. Trwa jego przesyłanie.
    [few] Na Dysku Google brakuje { $count } zapisanych wcześniej plików. Trwa ich przesyłanie.
   *[many] Na Dysku Google brakuje { $count } zapisanych wcześniej plików. Trwa ich przesyłanie.
}

kept-files-label = zachowane pliki
mode-kept-files = Pliki dostępne tylko na tym komputerze przeniesiono do folderu { $path }.

offline-complete = Na tym komputerze: { $total }
offline-progress = Pobrano { $cached } z { $total }
cache-usage = Zajęte miejsce: { $used }, w tym offline: { $offline }. Limit: { $limit } (bez plików offline).
cache-cleared = Zwolniono { $freed }. Pliki zostaną ponownie pobrane przy otwarciu.

## CLI

cli-about = Niezależny klient Dysku Google dla Linuksa z lokalną konfiguracją OAuth. Używaj tylko tymczasowych danych testowych.
cli-heading-usage = Użycie:
cli-heading-commands = Polecenia
cli-heading-arguments = Argumenty
cli-heading-options = Opcje
cli-help = Wyświetl pomoc
cli-version = Wyświetl wersję
cli-account-about = Zarządzaj połączonymi kontami Google
cli-account-list-about = Wyświetl połączone konta
cli-account-remove-about = Odłącz konto (pliki lokalne pozostaną na komputerze)
cli-account-remove-email = Adres e-mail konta do odłączenia
cli-account-add-about = Połącz konto Google w przeglądarce
cli-account-status-about = Pokaż wykorzystanie miejsca na połączonych kontach
cli-account-status-email = Tylko to konto (domyślnie wszystkie)
cli-account-add-waiting = Oczekiwanie na zalogowanie…
cli-account-add-stream = Gdy działa aplikacja Revolution Drive lub polecenie „revolution-drive daemon”, w folderze { $path } widać całą zawartość Dysku Google. Pliki są pobierane przy otwarciu. Aby skopiować wybrane foldery na komputer, uruchom „revolution-drive config mode { $email } mirror”.
cli-account-list-empty = Brak połączonych kont.
cli-config-about = Wyświetl lub zmień ustawienia
cli-config-show-about = Wyświetl bieżące ustawienia
cli-config-sync-root-about = Zmień folder z synchronizowanymi kontami
cli-config-sync-root-path = Nowy folder synchronizacji
cli-sync-about = Wybierz, co synchronizować
cli-sync-folders-about = Wyświetl dyski lub podfoldery folderu. Znak [x] wskazuje wybrane elementy
cli-sync-folders-folder = Identyfikator folderu (domyślnie wyświetlane są dyski konta)
cli-sync-select-about = Synchronizuj folder wraz z całą zawartością
cli-sync-deselect-about = Wyklucz folder z synchronizacji (niedostępne w tej wersji)
cli-sync-folder-id = Identyfikator folderu lub dysku z polecenia „sync folders”
cli-account-email = Adres e-mail konta
cli-settings-sync-root = Folder synchronizacji: { $path }
cli-settings-selection = { $email }: { $count ->
    [0] nie wybrano żadnego folderu
    [one] wybrano 1 folder
    [few] wybrano { $count } foldery
   *[many] wybrano { $count } folderów
}
cli-sync-root-changed = Zmieniono folder synchronizacji na { $path }. Przeniesiono tam synchronizowane pliki.
cli-folder-selected = Wybrano folder. Zostanie pobrany przy następnej synchronizacji.
cli-folder-deselected = Wykluczono folder. Zachowane kopie lokalne nie będą już aktualizowane.
cli-no-folders = Brak podfolderów.
cli-sync-run-about = Pobierz wybrane foldery jednego konta lub wszystkich kont
cli-sync-run-email = Tylko to konto (domyślnie wszystkie)
cli-sync-nothing-selected = { $email }: nie wybrano folderów. Wybierz je poleceniem „revolution-drive sync select”.
cli-sync-keep-local = Opcja archiwalna, niedostępna w tej wersji
cli-sync-remove-local = Usuwanie kopii lokalnych jest niedostępne w tej wersji
cli-folder-deselected-removed = Wykluczono folder. { $removed ->
    [one] Usunięto z komputera 1 element.
    [few] Usunięto z komputera { $removed } elementy.
   *[many] Usunięto z komputera { $removed } elementów.
}
cli-daemon-about = Synchronizuj konta na pierwszym planie bez interfejsu graficznego
cli-daemon-started = Revolution Drive działa i sprawdza Dysk Google co { $secs } s. Aby zatrzymać program, naciśnij Ctrl+C.
cli-daemon-stopped = Zatrzymano Revolution Drive.
cli-status-about = Pokaż, co Revolution Drive robi w tle
cli-status-not-running = Revolution Drive nie działa w tle. Otwórz aplikację lub uruchom „revolution-drive daemon”.
cli-sync-rerun = Jeśli usługa w tle nie działa, po upływie opóźnienia bezpieczeństwa ponownie uruchom to samo polecenie synchronizacji.
cli-sync-requested = Wysłano do działającej w tle aplikacji Revolution Drive żądanie natychmiastowej synchronizacji.
cli-daemon-already-running = Revolution Drive już działa w tle jako aplikacja w zasobniku systemowym lub inny proces „revolution-drive daemon”.
cli-sync-confirm-deletions = Przenieś do kosza na Dysku Google pliki usunięte z komputera, nawet jeśli jest ich wiele
cli-sync-restore-deletions = Pobierz ponownie pliki usunięte z komputera, pozostawiając je na Dysku Google
cli-trash-about = Przeglądaj kosz na Dysku Google i przywracaj z niego elementy
cli-trash-list-about = Wyświetl zawartość kosza (elementy są przechowywane przez 30 dni)
cli-trash-restore-about = Przywróć element do pierwotnej lokalizacji
cli-trash-item-id = Identyfikator elementu z polecenia „trash list”
cli-trash-empty = Kosz jest pusty.
cli-trash-entry = { $name }  (lokalizacja: { $location })  [{ $id }]
cli-stream-about = Pokaż całą zawartość Dysku Google w folderze i pobieraj pliki dopiero przy otwarciu
cli-stream-mountpoint = Folder, w którym pojawi się zawartość dysku (musi być pusty, a jeśli nie istnieje, zostanie utworzony)
cli-stream-mounted = Dysk Google jest dostępny w folderze { $path }. Aby zakończyć, naciśnij Ctrl+C.
cli-stream-unmounted = Zamknięto folder Dysku Google.
cli-config-mode-about = Twórz kopie lustrzane wybranych folderów lub pobieraj pliki z całego dysku na żądanie
cli-config-mode-value = „mirror” lub „stream”
cli-mode-stream = { $email }: w folderze konta widać cały Dysk Google, a pliki są pobierane na żądanie.
cli-mode-mirror = { $email }: włączono kopie lustrzane wybranych folderów. Wybierz je poleceniem „revolution-drive sync select”.
cli-stream-already-mounted = Działająca w tle aplikacja Revolution Drive już udostępnia pliki na żądanie w folderze konta { $email }.
cli-offline-about = Zachowaj na komputerze pliki i foldery pobierane na żądanie, aby korzystać z nich bez internetu
cli-offline-add-about = Udostępnij plik lub folder offline
cli-offline-remove-about = Wyłącz dostęp do pliku lub folderu offline (pozostanie na Dysku Google)
cli-offline-list-about = Wyświetl elementy dostępne offline
cli-offline-path = Ścieżka w folderze konta z plikami na żądanie, np. ~/RevolutionDrive/ty@example.com/Mój dysk/Dokumenty
cli-offline-added = „{ $name }” będzie dostępny na tym komputerze. Trwa pobieranie w tle.
cli-offline-removed = Wyłączono dostęp offline do elementu „{ $name }”.
cli-offline-empty = Brak elementów dostępnych offline.
cli-offline-outside = Ścieżka { $path } jest poza folderem połączonego konta.
cli-offline-not-streamed = Na koncie { $email } są kopie lustrzane folderów, które zawsze są dostępne lokalnie. Opcja offline dotyczy kont z plikami na żądanie.
cli-cache-about = Zarządzaj pamięcią podręczną plików na żądanie
cli-cache-show-about = Pokaż, ile miejsca zajmuje pamięć podręczna
cli-cache-clear-about = Usuń pobraną zawartość z wyjątkiem plików dostępnych offline (bez zmian na Dysku Google)
cli-cache-limit-about = Ustaw limit pamięci podręcznej (bez plików dostępnych offline)
cli-cache-size = Rozmiar, np. 5G lub 500M
cli-cache-invalid-size = nieprawidłowy rozmiar, podaj np. 5G, 500M lub 1.5G
cli-cache-limit-set = Nowy limit pamięci podręcznej: { $limit }.

## GUI

gui-files-left = { $count ->
    [one] Pozostał { $count } plik
    [few] Pozostały { $count } pliki
    [many] Pozostało { $count } plików
   *[other] Pozostało { $count } pliku
}
gui-export-replace-body = Aplikacja przekonwertuje { $format } z powrotem i zastąpi całą treść oryginalnego dokumentu Google. Zmianę zobaczą także osoby, którym go udostępniono. Część formatowania lub funkcji może zostać utracona.
gui-accounts-title = Konta
gui-no-accounts-title = Brak kont
gui-no-accounts-description = Tutaj pojawią się połączone konta Google.
gui-load-error-title = Nie udało się wczytać kont
gui-remove-account = Odłącz konto
gui-remove-confirm-title = Odłączyć konto { $email }?
gui-remove-confirm-body = Synchronizacja konta zostanie zatrzymana. Pliki zapisane na tym komputerze pozostaną na nim.
gui-cancel = Anuluj
gui-remove = Odłącz
gui-add-account = Dodaj konto
gui-add-waiting-title = Zaloguj się przez Google
gui-add-waiting-body = Kontynuuj w przeglądarce. Jeśli się nie otworzyła, skorzystaj z poniższego odnośnika.
gui-open-browser = Otwórz stronę logowania
gui-quota-loading = Sprawdzanie miejsca…
gui-quota-error = Nie udało się sprawdzić miejsca
gui-main-menu = Menu główne
gui-preferences = Preferencje
gui-about = O aplikacji Revolution Drive
gui-quit = Zakończ
gui-about-comments = Niezależny klient Dysku Google dla Linuksa z lokalną konfiguracją OAuth. Używaj tylko tymczasowych danych testowych.
gui-about-contributors = Współtwórcy Revolution Drive
gui-storage = Miejsce na dysku
gui-sync-group = Synchronizacja
gui-folders = Foldery do synchronizacji
gui-folders-count = { $count ->
    [0] Nie wybrano żadnego folderu
    [one] Wybrano 1 folder
    [few] Wybrano { $count } foldery
   *[many] Wybrano { $count } folderów
}
gui-folders-description = Cała zawartość wybranego folderu zostanie pobrana na ten komputer.
gui-folders-inherited = Folder jest synchronizowany, ponieważ wybrano folder nadrzędny.
gui-no-subfolders = Brak podfolderów
gui-sync-now = Synchronizuj teraz
gui-sync-never = W tej sesji nie było jeszcze synchronizacji
gui-syncing = Synchronizowanie…
gui-report-conflicts = { $count ->
    [one] 1 element wymaga uwagi
    [few] { $count } elementy wymagają uwagi
   *[many] { $count } elementów wymaga uwagi
}
gui-report-copies = { $count ->
    [one] Zmieniono 1 plik po obu stronach. Zachowano kopię z powodu konfliktu
    [few] Zmieniono { $count } pliki po obu stronach. Zachowano kopie z powodu konfliktu
   *[many] Zmieniono { $count } plików po obu stronach. Zachowano kopie z powodu konfliktu
}
gui-report-failures = { $count ->
    [one] Nie udało się zsynchronizować 1 elementu
   *[other] Nie udało się zsynchronizować { $count } elementów
}
gui-report-skipped = { $count ->
    [one] Pominięto 1 element
    [few] Pominięto { $count } elementy
   *[many] Pominięto { $count } elementów
}
gui-skipped-shortcut = Skrót na Dysku Google
gui-skipped-locked = Właściciel nie zezwala na pobieranie
gui-open-folder = Otwórz folder
gui-sync-root = Folder synchronizacji
gui-sync-root-change = Zmień…
gui-sync-root-note = Każde konto ma w nim osobny folder. Zmiana lokalizacji spowoduje przeniesienie synchronizowanych plików.
gui-deselect-title = Wykluczenie folderu „{ $name }”
gui-deselect-body = Wykluczanie folderów jest wyłączone w tej wersji. Pliki na komputerze i na Dysku Google pozostaną bez zmian.
gui-deselect-keep = Opcja niedostępna
gui-deselect-remove = Usuwanie niedostępne
gui-deselect-removed = { $removed ->
    [one] Usunięto z komputera 1 element
    [few] Usunięto z komputera { $removed } elementy
   *[many] Usunięto z komputera { $removed } elementów
}
gui-deselect-kept = { $count ->
    [one] Zachowano 1 plik zmieniony na tym komputerze
    [few] Zachowano { $count } pliki zmienione na tym komputerze
   *[many] Zachowano { $count } plików zmienionych na tym komputerze
}
gui-deselect-kept-files = Wykluczono folder. Zachowane pliki nie będą już aktualizowane.
gui-background-group = Działanie w tle
gui-autostart = Uruchamiaj po zalogowaniu
gui-autostart-subtitle = Synchronizuj pliki w zasobniku systemowym bez otwierania okna
gui-autostart-reason = Rozpocznij synchronizację Dysku Google zaraz po zalogowaniu
gui-autostart-failed = Nie udało się zmienić ustawienia uruchamiania po zalogowaniu: { $details }
gui-host-elsewhere = Inny proces Revolution Drive (np. „revolution-drive daemon”) już synchronizuje pliki w tle.
tray-open = Otwórz Revolution Drive
tray-sync-now = Synchronizuj teraz
tray-pause = Wstrzymaj synchronizację
tray-resume = Wznów synchronizację
tray-quit = Zakończ
gui-deletions-title = { $count ->
    [one] Usunięto 1 plik z tego komputera
    [few] Usunięto { $count } pliki z tego komputera
   *[many] Usunięto { $count } plików z tego komputera
}
gui-deletions-body = Przenieść usunięte pliki do kosza na Dysku Google, skąd można je przywrócić przez 30 dni, czy pobrać je ponownie?
gui-deletions-restore = Przywróć pliki
gui-deletions-trash = Przenieś do kosza
gui-sync-title = Synchronizacja
gui-shared-drives = Dyski współdzielone
gui-shared-drives-description = Dyski udostępnione Ci przez zespół lub organizację.
gui-notifications = Powiadomienia
gui-notifications-subtitle = Powiadamiaj o konfliktach i problemach z synchronizacją
gui-trash = Kosz na Dysku Google
gui-trash-subtitle = Przywróć elementy usunięte w ciągu ostatnich 30 dni
gui-trash-empty-title = Kosz jest pusty
gui-trash-empty-description = Elementy usunięte z Dysku Google pozostają tutaj przez 30 dni.
gui-trash-restore = Przywróć
gui-trash-entry = Lokalizacja: { $location }
gui-trash-entry-dated = Lokalizacja: { $location } · usunięto { $date }
gui-mode = Tryb
gui-mode-mirror = Kopie lustrzane wybranych folderów
gui-mode-stream = Pliki na żądanie z całego dysku
gui-mode-mirror-subtitle = Wybrane foldery są kopiowane na komputer i dostępne offline
gui-mode-stream-subtitle = Widać wszystkie pliki. Pobieranie rozpoczyna się przy otwarciu
gui-mode-stream-title = Włączyć pliki na żądanie dla całego dysku?
gui-mode-stream-body = W folderze konta zobaczysz całą zawartość Dysku Google. Pliki będą pobierane przy otwieraniu. Pobrane kopie zostaną usunięte z komputera, ale pozostaną na Dysku Google i znów pojawią się w folderze. Pliki dostępne tylko na tym komputerze zostaną przeniesione do osobnego folderu.
gui-mode-stream-action = Włącz pliki na żądanie
gui-mode-mirror-title = Tworzyć kopie lustrzane wybranych folderów?
gui-mode-mirror-body = W folderze konta znajdą się kopie wybranych folderów. Będą synchronizowane i dostępne offline. Wybierz je w sekcji „Foldery do synchronizacji”.
gui-mode-mirror-action = Włącz kopie lustrzane
gui-mode-switched = Zmieniono tryb.
gui-offline = Dostępne offline
gui-offline-subtitle = Pliki i foldery przechowywane na komputerze do użytku bez internetu
gui-offline-description = Wybrane elementy są pobierane w całości i na bieżąco aktualizowane. Pozostałe są pobierane dopiero przy otwarciu.
gui-offline-empty = Lista jest pusta. Dodaj pliki lub foldery za pomocą powyższych przycisków.
gui-offline-add-file = Dodaj plik
gui-offline-add-folder = Dodaj folder
gui-offline-remove = Wyłącz dostęp offline
gui-cache-group = Pliki na żądanie
gui-cache-description = W trybie plików na żądanie otwarte pliki trafiają do pamięci podręcznej, aby następnym razem otwierały się szybciej.
gui-cache-usage = Zajęte miejsce
gui-cache-calculating = Obliczanie…
gui-cache-limit = Limit pamięci podręcznej
gui-cache-limit-subtitle = Po przekroczeniu limitu starsze dane są usuwane. Pliki offline nie wliczają się do limitu
gui-cache-clear = Wyczyść pamięć podręczną
gui-cache-clear-subtitle = Zwalnia miejsce i zachowuje pliki offline
gui-cache-clear-action = Wyczyść
gui-cache-clear-title = Wyczyścić pamięć podręczną?
gui-cache-clear-body = Pobrane dane zostaną usunięte z komputera z wyjątkiem plików dostępnych offline. Na Dysku Google nic się nie zmieni. Przy otwarciu pliki zostaną pobrane ponownie.

## Errors

error-account-not-found = Nie znaleziono konta o adresie e-mail { $email }.
error-invalid-email = Nieprawidłowy adres e-mail: { $email }
error-storage = Nie udało się uzyskać dostępu do zapisanych danych: { $details }
error-no-config-dir = Nie udało się ustalić katalogu konfiguracji. Czy ustawiono zmienną $HOME?
error-missing-credentials = Brak zapisanych danych logowania do konta { $email }. Dodaj konto ponownie.
error-auth = Autoryzacja nie powiodła się. Sprawdź połączenie i spróbuj ponownie. Jeśli zgoda została cofnięta, połącz konto ponownie.
error-credentials = Nie udało się uzyskać dostępu do systemowego magazynu kluczy: { $details }
error-drive = Żądanie do Dysku Google nie powiodło się: { $details }
error-oauth-client-missing = Zaimportuj klienta poleceniem account import lub wybierz zapisany profil poleceniem account add --profile.
error-invalid-sync-root = Wybierz bezwzględną ścieżkę bez dowiązań symbolicznych, oddzielną od prywatnych danych aplikacji. { $path }
error-not-a-folder = Ten element nie jest folderem: { $id }
error-sync-in-progress = To konto jest już synchronizowane przez ten lub inny proces Revolution Drive.
error-dbus = Nie udało się skorzystać z magistrali sesji (D-Bus): { $details }
error-local-folder-missing = Brakuje synchronizowanego folderu { $path }. Sprawdź, czy dysk jest zamontowany. Na Dysku Google nic się nie zmieniło. Synchronizacja zostanie wznowiona, gdy folder znów będzie dostępny.
error-mass-deletion = Liczba plików usuniętych z komputera: { $count }. Potwierdź przeniesienie ich do kosza na Dysku Google lub przywróć je na komputerze.
error-folder-exists = Folder { $path } już istnieje. Wybierz inną lokalizację albo najpierw przenieś lub usuń ten folder.
error-mount = Nie udało się wyświetlić Dysku Google w folderze { $path }: { $details }
error-pending-uploads = { $count ->
    [one] Na Dysku Google brakuje jeszcze 1 pliku zapisanego w folderze z plikami na żądanie. Spróbuj ponownie po jego przesłaniu.
    [few] Na Dysku Google brakuje jeszcze { $count } plików zapisanych w folderze z plikami na żądanie. Spróbuj ponownie po ich przesłaniu.
   *[many] Na Dysku Google brakuje jeszcze { $count } plików zapisanych w folderze z plikami na żądanie. Spróbuj ponownie po ich przesłaniu.
}
error-mount-not-empty = Folder { $path } nie jest pusty, więc nie można w nim wyświetlić Dysku Google. Przenieś jego zawartość w inne miejsce.

# First-run accessibility labels for installed application checks.
gui-oauth-setup-title = Skonfiguruj logowanie przez Google
gui-language-label = Język
gui-language-system = Język systemu
gui-language-name = Polski
gui-apply = Zastosuj
gui-oauth-setup-body = Wybierz +, aby zaimportować plik JSON klienta OAuth dla aplikacji komputerowej lub wpisać jego dane. Hasło Google podawaj tylko w witrynie Google w przeglądarce.
gui-oauth-saved = Użyj zapisanego profilu
gui-oauth-custom = Zapisz klienta i kontynuuj
gui-oauth-import = Importuj JSON
gui-oauth-client-id = Identyfikator klienta OAuth
gui-oauth-client-secret = Tajny klucz klienta OAuth
gui-keyring-title = Bezpieczny magazyn jest niedostępny
gui-keyring-body = Odblokuj systemowy magazyn kluczy i spróbuj ponownie. Dostęp jest wstrzymany do czasu przywrócenia magazynu.
gui-retry = Ponów próbę
cli-oauth-import = Zapisz klienta OAuth aplikacji komputerowej z pliku JSON lub wpisz obie wartości w prywatnym terminalu
cli-oauth-forget = Usuń nieużywany lokalny profil klienta OAuth
error-oauth-remove = Nie można usunąć profilu. Sprawdź magazyn kluczy i odłącz powiązane konta.
error-oauth-input = Nieprawidłowe dane klienta. Sprawdź plik JSON lub wpisz obie wartości w terminalu albo aplikacji.
oauth-input-guidance = Zaimportuj klienta OAuth dla aplikacji komputerowej lub podaj jego dane. Hasło Google wpisuj tylko w witrynie Google w przeglądarce.
error-isolation = Sprawdź konto, zamontowane foldery i wybór plików offline. Spróbuj ponownie po zakończeniu innych zmian.
error-vault-durability = Zmiana danych logowania jest aktywna. Po awarii może zostać utracona. Przed kolejną próbą sprawdź zapisany profil i konto.

# Safety review actions. Keep the desktop notification free of private details.
mass-notification = Wykryto nietypową aktywność plików. Synchronizacja wszystkich kont została wstrzymana.
mass-details = Pokaż szczegóły zmian
mass-close = Zamknij aplikację
mass-approve = Panuję nad sytuacją
recovery-paused = Przywrócono bazę danych. Synchronizacja pozostanie wstrzymana do czasu przejrzenia i zatwierdzenia bieżącego raportu, nawet jeśli nie ma różnic.
recovery-keep = Pozostaw synchronizację wstrzymaną
recovery-approve = Zatwierdź i wznów synchronizację
history-privacy = Revolution Drive zapisuje zawartość plików i metadane w archiwum bez szyfrowania.
history-restore = Przywróć jako nową wersję i zsynchronizuj
history-copy = Przywróć jako osobny plik. Kopia w synchronizowanym folderze zostanie przesłana.
history-save = Zapisz jako. Plik zapisany w synchronizowanym folderze zostanie przesłany.
space-shortfall = Operacja wymaga { $required }. Dostępne miejsce to { $available }. Zwolnij jeszcze { $missing }. Bieżący plik pozostaje bez zmian.
mass-count =
    { $count ->
        [one] { $count } plik
        [few] { $count } pliki
        [many] { $count } plików
       *[other] { $count } pliku
    }

recovery-blocked = Synchronizacja jest wstrzymana. Sprawdź prywatną pamięć lokalną, zgodność baz danych i stan odzyskiwania. Zachowaj wszystkie pliki baz i dane oczekujące.

profile-create = Utwórz nowy profil lokalny
profile-needed = Przy pierwszej instalacji utwórz tutaj profil lokalny lub uruchom revolution-drive initialize. Jeśli ta instalacja była już używana, zatrzymaj się i sprawdź położenie danych.
backup-failed = Nie udało się utworzyć kopii bazy danych. Zachowaj istniejące kopie i sprawdź pamięć lokalną.

analysis-run = Uruchom analizę odzyskiwania
analysis-incomplete = Analiza jest niepełna lub nieaktualna. Synchronizacja pozostaje wstrzymana. Sprawdź dostęp i ponów analizę.
analysis-report = Zdarzenie { $incident }, wersja raportu { $revision }. Kopia z { $date }. Odrzucone kopie { $rejected }. Konta { $accounts }. Zweryfikowane wpisy plików { $verified }. Różnice lub nierozstrzygnięte kontrole { $differences }. Synchronizacja jest wstrzymana.
analysis-prompt = Wpisz APPROVE, aby zatwierdzić raport i zezwolić na synchronizację po ponownej weryfikacji. Naciśnięcie Enter pozostawi synchronizację wstrzymaną.

reconstruct-start = Skonfiguruj konta ponownie
reconstruct-needed = Wybierz nowy, pusty folder synchronizacji. Stare pliki i niewysłane zmiany pozostaną na miejscu.
setup-missing = Brakuje bazy synchronizacji i pasujących kopii.
setup-rejected = Brakuje bazy synchronizacji. Żadna kopia nie przeszła weryfikacji.
setup-damaged = Baza synchronizacji jest uszkodzona. Nie znaleziono sprawnej kopii.
setup-retry = Ponów wykrywanie
setup-folder = Pełna ścieżka do nowego pustego folderu
setup-invalid = Sprawdź konta i folder. Wybierz dostępne, puste miejsce poza wcześniejszymi folderami i danymi aplikacji.
setup-summary = Potwierdź każdą starą i nową lokalizację. Starsze ustawienia mogą nie zawierać identyfikatora starego katalogu. Wybierz nowy pusty katalog. Oczekujące zmiany pozostaną w starym profilu. Pobieranie ruszy po ponownym wyborze katalogów.
setup-confirm = Wpisz SETUP, aby potwierdzić to konto.
setup-apply = Potwierdź nowe lokalizacje
setup-done = Zapisano konfigurację. Otwórz ponownie aplikację i wybierz foldery dla każdego konta.
review-count = Nierozwiązane blokady { $count }
review-select = Zaznacz widoczne pliki
review-sort = Odwróć kolejność kont i ścieżek
review-local = Użyj lokalnej
review-drive = Użyj wersji z Dysku
review-both = Zachowaj obie
review-later = Później
review-preview = Zgodne { $apply } · Pominięte dla bezpieczeństwa { $skip }
review-save = Zapisz te decyzje
review-queued = Ta lokalna zmiana czeka w kolejce. Wysyłanie jeszcze się nie rozpoczęło.
review-queued-local = Po zatwierdzeniu aplikacja zapisze prywatną kopię wersji z Dysku. Następnie wyśle zmianę z kolejki i zastąpi wersję na Dysku dla wszystkich współpracowników.
review-queued-drive = Zatwierdzenie anuluje oczekującą wysyłkę. Przed pobraniem wersji z Dysku aplikacja zachowa lokalną zmianę w prywatnej kopii odzyskiwania.
review-queued-both = Zatwierdzenie anuluje oczekującą aktualizację. Oryginał pozostanie na Dysku. Aplikacja zachowa zmianę w prywatnej kopii i wyśle osobny plik pod poniższą nazwą. Współpracownicy mogą go zobaczyć.
review-queued-later = Zmiana pozostanie w kolejce. Odzyskiwanie i synchronizacja pozostaną wstrzymane.
review-local-body = Po zabezpieczeniu kopii plik lokalny zastąpi wersję na Dysku dla wszystkich współpracowników.
review-drive-body = Pobierz wersję z Dysku. Zmiany lokalne pozostaną w prywatnej kopii odzyskiwania.
review-both-body = Wersja z Dysku zachowa nazwę. Lokalna zmiana będzie synchronizowana pod poniższą nazwą i może być widoczna dla współpracowników. Aplikacja zachowa też prywatną kopię lokalnych zmian.
problems-title = Problemy
problem-retry = Ponów transfer
problem-retry-all = Ponów wszystkie dostępne transfery
problem-stale = Problem jest niedostępny lub się zmienił. Sprawdź bieżące problemy.
problem-empty = Brak bieżących problemów
problem-queued = Zaplanowano sprawdzenie przy następnej dozwolonej synchronizacji.
problem-unconfirmed = Nie udało się potwierdzić wysłania
problem-allocation = Nie udało się zarezerwować identyfikatorów na Dysku. Pliki pozostały na urządzeniu. Sprawdź dostęp i ponów próbę po upływie czasu wskazanego przez usługę.
problem-failed = Wysyłanie nie powiodło się
problem-wait = Oczekiwanie na wysłanie
problem-rounds = Wysłania { $writes } · Kontrole { $checks } · Ostatnia próba { $time } · Najwcześniejsza próba { $next }
problem-permissions = Przed ponowieniem sprawdź dostęp i wolne miejsce.
problem-verify = Wynik jest nieznany. Zachowaj obie wersje. Ponowienie sprawdza poprzedni transfer bez ponownego wysłania.
problem-rejected = Usługa odrzuciła żądanie. Ponów po upływie czasu oczekiwania.
problem-offline = Sprawdź połączenie
problem-conflict = Przejrzyj sprzeczne wersje przed kontynuowaniem
problem-download = Sprawdź pobieranie i wolne miejsce
problem-signin = Sprawdź logowanie i odblokuj bazę kluczy
problem-storage = Sprawdź miejsce, uprawnienia i kopie zapasowe
problem-technical = Pokaż szczegóły techniczne
problem-copy = Kopiuj błąd bez danych prywatnych
tray-active = Trwa synchronizacja
reminder-label = Przypomnienia o problemach
reminder-auto = Automatyczne
reminder-5 = Co 5 minut
reminder-15 = Co 15 minut
reminder-30 = Co 30 minut
reminder-60 = Co 60 minut
reminder-once = Tylko pierwsze powiadomienie
review-accounts = Wszystkie konta
review-types = Wszystkie różnice
review-competing = Obie wersje
review-local-only = Tylko lokalnie
review-drive-only = Tylko na Dysku
review-pending = Oczekujące operacje
review-identity = Nie udało się potwierdzić tożsamości elementu i obu wersji. Zachowaj wszystkie kopie i sprawdź dostęp. Następnie ponów porównanie lub wyszukaj inną kopię zapasową.
review-generation = W kopii może brakować ostatnich operacji. Zachowaj dane lokalne i sprawdź, czy istnieje nowsza zweryfikowana kopia.
review-operation = Operacja lub konflikt pozostaje bez potwierdzenia. Zachowaj oczekujące dane.
review-access = Sprawdź lokalny folder, zamontowanie dysku i prawa odczytu, a następnie ponów porównanie.
review-provider = Nie udało się potwierdzić bieżących plików na Dysku Google. Sprawdź połączenie i uprawnienia, a następnie ponów porównanie.
review-changed = Profil lub wybór folderów uległ zmianie. Sprawdź konta i ponów porównanie.
review-owner = Pierwotne konto jest niedostępne. Sprawdź listę kont i dostęp.
# Frozen observation counts. Each rule shows distinct files / threshold and its own window.
mass-total = Liczba różnych plików zaobserwowanych w ciągu { $seconds } s przed wstrzymaniem — { $files }.
mass-breakdown = Dodane { $add } · Zmieniona lub zastąpiona zawartość { $replace } · Usunięte { $remove } · Zmieniona nazwa { $rename } · Zmienione rozszerzenie { $extension } · Tylko przeniesione { $move }. Jeden plik może należeć do kilku kategorii. Zmiana rozszerzenia liczy się też jako zmiana nazwy. Zachowaj oczekujące pliki i sprawdź wszystkie urządzenia przed wznowieniem.
mass-held = Synchronizacja wszystkich kont została wstrzymana.
problem-deletions = Sprawdź lokalne usunięcia przed kontynuowaniem.
mass-detected = Okno czasowe wskazuje, kiedy wykryto zmiany. Faktyczny czas edycji jest nieznany.
mass-limited = Część szczegółów jest niedostępna. Synchronizacja wszystkich kont pozostaje wstrzymana.
mass-scope = Wykryto { $when } · Liczba objętych kont { $accounts }
mass-incoming = Z Dysku na to urządzenie
mass-outgoing = Z tego urządzenia na Dysk
mass-revision = Rewizja incydentu { $revision } · Liczba folderów objętych zmianami { $folders }
mass-unavailable = Synchronizacja wszystkich kont została wstrzymana. Zapisane dane nie wystarczają do potwierdzenia liczby plików ani przyczyny alarmu. Zachowaj oczekujące pliki i sprawdź wszystkie urządzenia.
mass-all = Wszystkie zmiany
mass-content = Zmiany zawartości
mass-deletions = Usunięcia
mass-renames = Zmiany nazw
mass-extensions = Zmiany rozszerzeń
mass-trigger = Przyczyna wstrzymania — { $name } · { $count } / { $threshold } w ciągu { $seconds } s
mass-rule = Poniżej progu — { $name } · { $count } / { $threshold } w ciągu { $seconds } s
problem-schedule = Wstrzymano żądania do Dysku
problem-schedule-detail = Nie można potwierdzić czasu oczekiwania na kolejne żądanie. Zachowaj pliki profilu i poproś o pomoc w sprawdzeniu harmonogramu. Otwarcie tego komunikatu nie wznawia pracy.
problem-mount = Nie można uruchomić trybu Stream. Sprawdź katalog montowania i prywatną pamięć podręczną.
setup-protected = Oczekujące dane pozostają w starym profilu. Lista obejmuje tylko zweryfikowane wpisy Stream. Inne pliki mogą nadal wymagać odzyskania.
setup-inspect = Sprawdź oczekujące pliki Stream

## Diagnostics and recovery review
diag-title = Diagnostyka
diag-advanced = Zaawansowane
diag-status = Stan aplikacji
diag-activity = Historia aktywności
diag-databases = Bazy danych
diag-backups = Kopie zapasowe
diag-journal = Dziennik operacji
diag-report = Raport diagnostyczny
diag-check = Sprawdź ponownie integralność
diag-checked = Ostatnia kontrola
diag-stable = Stan lokalny zweryfikowany. Ostatnie zmiany znajdziesz w historii, a dostęp do kont sprawdzisz w Problemach.
diag-limited = Część kontroli jest niedostępna. Sprawdź dostęp do dysku i ponów próbę. Synchronizacja nie uzyskuje zgody.
diag-verified = Zweryfikowano
diag-unavailable = Niedostępne
diag-state = Powiązania i oczekujące operacje
diag-index = Indeks przeglądania w trybie Stream
diag-versions = Indeks wersji plików
diag-automatic = Revolution Drive automatycznie zapisuje punkty odzyskiwania. Wybierz zweryfikowaną kopię, aby przejrzeć zmiany przed wznowieniem synchronizacji.
diag-point = Automatyczny punkt odzyskiwania
diag-audit = Ostatnia pełna kontrola dziennika
diag-active = Aktywne dane dziennika
diag-snapshot-size = Kopie baz danych
diag-incident-files = Pliki zachowane po odzyskiwaniu
diag-incident-allocated = Miejsce na dysku zajęte przez pliki odzyskiwania
diag-reserved-here = Miejsce zarezerwowane dla tej instalacji
diag-space-shortfall = Brakujące miejsce dla największej oczekującej operacji
diag-reserved-volume = Łączne rezerwacje na tym woluminie wraz z tą instalacją
diag-allocated = Miejsce na dysku zajęte przez kopie i dziennik
diag-wal = Dziennik zapisu bazy danych
diag-growth = Dane odzyskiwania zajmują więcej miejsca niż oczekiwano. Sprawdź niepełne kopie i wolne miejsce.
diag-retention-waiting = Dodatkowe kopie pozostają na dysku, dopóki korzysta z nich czytnik lub punkt odtworzenia albo do zakończenia kolejnej konserwacji.
diag-pinned = Nierozstrzygnięte zmiany nadal wymagają wcześniejszej historii. Chronione dane pozostają na dysku.
diag-hourly = Godzinowa
diag-daily = Dzienna
diag-pre-migration = Przed migracją
diag-pre-recovery = Przed odzyskaniem
diag-copies = Zweryfikowane kopie { $valid } · Odrzucone przy kontroli tożsamości lub integralności { $bad }
diag-restore = Odtwórz w izolacji
diag-restore-body = Oryginał zostanie zachowany. Synchronizacja zostanie wstrzymana do ponownego porównania i zatwierdzenia. Zamknij pozostałe klienty.
diag-done = Sprawdź ponownie, aby zobaczyć nowy stan.
diag-rescan = Poszukaj nowszych kopii
diag-interval = Zweryfikowany zakres { $start } – { $end } · { $size } B. Kopie i oczekujące operacje chronią starsze wpisy.
diag-technical = Szczegóły techniczne
diag-reveal = Sprawdź dostęp i pokaż lokalne nazwy
diag-search = Szukaj w historii
diag-date = Data lub godzina
diag-action = Czynność
diag-result = Wynik
diag-next = Następna strona
diag-prev = Poprzednia strona
diag-empty = Brak pasujących wpisów w dostępnej historii.
diag-hour = Ostatnia godzina
diag-day = Ostatnie 24 godziny
diag-week = Ostatnie 7 dni
diag-custom = Własny zakres
diag-from = Od, np. 2026-01-01T10:00:00Z
diag-until = Do (bez końca przedziału), np. 2026-01-01T12:00:00+01:00
diag-preview = Podejrzyj oba pliki
diag-save = Zapisz lokalny ZIP
diag-saved = ZIP zapisano lokalnie.
diag-total = Zarejestrowane zmiany w okresie { $count }
diag-partial = Dane są częściowe. Może brakować starszych zdarzeń, wersji systemu i niedostępnych kontroli.
diag-private = Bez nazw, ścieżek i surowych dzienników. Wybierz nowy plik poza zarządzanymi katalogami. Nic nie jest wysyłane. Ty decydujesz o udostępnieniu.
diag-failed = Sprawdź daty, wolne miejsce i dostęp. Odśwież podgląd i wybierz nowy plik lokalny.
diag-ack = Potwierdzam zapoznanie się z podsumowaniem
diag-ack-cli = Po przejrzeniu bieżącego podsumowania wpisz REVIEW.
diag-held = Zatwierdź odzyskanie i pozostaw synchronizację wstrzymaną
diag-require = Zapisz każdą decyzję i przejrzyj końcowe podsumowanie. Inne blokady pozostają aktywne.
diag-skipped = Wyłączono z tej decyzji
diag-cursor = Kontrola w tle
diag-name = Nazwa w trybie Stream
diag-mapping = Powiązanie pliku
diag-operation = Operacja na pliku
diag-upload = Wysyłanie
diag-download = Pobieranie
diag-trash = Przenieś do Kosza
diag-conflict = Konflikt
diag-queued = W kolejce
diag-sending = W toku
diag-uncertain = Nieznany wynik
diag-confirmed = Potwierdzono
diag-preserved = Zachowano
diag-retry = Zaplanowano ponowienie
diag-recorded = Zapisano
diag-blocked = Zablokowano
diag-class-manual = Ręczna
diag-reopen = Synchronizacja jest wstrzymana. Zamknij wszystkie klienty Revolution Drive i otwórz aplikację ponownie, aby sprawdzić kopię.
diag-recovered-creates = Operacje na Dysku potwierdzone po utracie odpowiedzi · { $count }
diag-recovered = Transakcje zweryfikowane od utworzenia kopii { $count }
diag-approved = Odzyskiwanie zatwierdzone. Synchronizacja pozostaje wstrzymana.
diag-gap = Nie można zweryfikować zakresu { $start } – { $end }. Pozostaw synchronizację wstrzymaną. Sprawdź pamięć i wyszukaj nowszą zweryfikowaną kopię.
diag-coverage = Dostępna historia · { $dates }
diag-advice = W sekcji Problemy sprawdź pamięć i dostęp do kont. Przed wznowieniem przejrzyj raport odzyskiwania.

temporary-title = Synchronizuj pliki tymczasowe
temporary-help = Dotyczy wszystkich kont. Zastosuj zmiany poniżej. Gotowe dokumenty synchronizują się także przy wyłączonej opcji. Po włączeniu inni mogą zobaczyć niedokończone pliki, a usunięcie zsynchronizowanej kopii może przenieść plik do kosza na Dysku. Wyłączenie zachowuje istniejące kopie.
temporary-patterns = Nazwy plików tymczasowych. Wpisz po jednym wzorcu w wierszu. Na przykład *.tmp pasuje do nazw z końcówką .tmp. Znak ? zastępuje jeden znak, a * dowolną liczbę znaków. Wielkość liter ma znaczenie.
temporary-reset = Przywróć domyślne
temporary-invalid = Podaj do 64 wzorców nazw po maksymalnie 255 bajtów. Usuń puste wiersze, ścieżki, znaki sterujące i wzorce złożone wyłącznie z symboli wieloznacznych.
temporary-saved = Zapisano ustawienia plików tymczasowych.
temporary-failed = Nie udało się zapisać ustawień. Poczekaj na zakończenie synchronizacji i ponownie otwórz ustawienia.
review-search = Szukaj plików i kont
diag-protection-deferred = Brakuje miejsca, aby kontynuować. Zwolnij miejsce na tym dysku. Revolution Drive automatycznie ponowi kontrolę.
diag-protection-held = Nie udało się potwierdzić ochrony. Zmiany wstrzymano. Sprawdź wolne miejsce i raport odzyskiwania. Zamknij wszystkie aplikacje Revolution Drive i uruchom ponownie, aby powtórzyć kontrolę.
diag-protection-check = Otwórz diagnostykę i sprawdź automatyczną ochronę.
diag-interrupted-trial = Pozostały pliki robocze po próbie migracji lub odtworzenia. Zachowaj je do wyjaśnienia i ponów kontrolę.
diag-incomplete-copy = Niepełna kopia blokuje usuwanie historii. Przywróć brakujące pliki i ponów kontrolę.
diag-before-repair = Przed naprawą
diag-epoch = Generacja dziennika
diag-archive-chain = Archiwum dziennika
diag-copy-chain = Historia od tej kopii
diag-broken-chain = Weryfikacja nie powiodła się
problem-parent-access = Dysk nie potwierdził prawa do dodawania elementów do folderu. Sprawdź uprawnienia i ponów próbę po upływie czasu oczekiwania.
