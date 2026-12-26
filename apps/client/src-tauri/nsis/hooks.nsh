; NSIS hooks for the «Связь» installer (Tauri v2 `bundle.windows.nsis.installerHooks`).
;
; This file is `!include`d near the top of Tauri's `installer.nsi`, before the
; `PRODUCTNAME`/`UNINSTKEY` defines and before the page declarations. That is
; why every piece that needs those defines lives inside a `NSIS_HOOK_*` macro
; (expanded later), and why the early autostart capture is a skip-page declared
; right here instead of a hook.
;
; The app can be running while hidden in the Windows cold tray, so there is no
; visible window the user could close. Stop the current process before the
; installer replaces the exe, otherwise NSIS fails with a “file in use” error.
; The client and its installed sidecar can both lock files. The profile (%APPDATA% and
; %LOCALAPPDATA%: SQLite history, E2E keys, search_index, cached media) lives
; outside the install directory and is never removed during an upgrade.

; ---------------------------------------------------------------------------
; Login autostart
; ---------------------------------------------------------------------------
; One per-user value, written here and by the app's `set_autostart_enabled`
; command (see `apps/client/src-tauri/src/autostart.rs`). Both sides must keep
; the same three strings; the Rust unit test `registry_contract_is_stable`
; pins them so a rename cannot silently orphan an installed user's entry:
;
;   key   HKCU\Software\Microsoft\Windows\CurrentVersion\Run
;   name  SvyazNode
;   data  "<full path to svyaz-node.exe>" --autostart
;
; The path is always quoted: %LOCALAPPDATA%\Svyaz and Program Files contain
; spaces, so an unquoted Run value would be split by the shell.
;
; The value name is latin on purpose — it is a technical identifier that avoids
; clobbering the `Run\Svyaz` entry of a legacy 0.6.x build installed side by
; side.
!define AUTOSTART_RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define AUTOSTART_VALUE "SvyazNode"
!define AUTOSTART_FLAG "--autostart"

; ---------------------------------------------------------------------------
; svyaz-node:// protocol
; ---------------------------------------------------------------------------
; The first-run QR links to `svyaz-node://setup?url=…&node_id=…&token=…`.
; Registering the scheme per user lets a scanned link from the browser or the
; phone hand-off open the client. The app forwards `%1` into its deep-link
; intake (`DeepLinkState`); a second launch is intercepted by the single
; instance plugin, so the URL reaches the running tray process.
!define DEEP_LINK_PROTOCOL_KEY "Software\Classes\svyaz-node"

!include LogicLib.nsh
!include nsDialogs.nsh

; Checkbox state resolved before any page is shown: 1 = “on”, 0 = “off”.
Var AutostartCheckboxState
Var AutostartCheckboxHwnd

; Capture the *current* state before any page can change the system.
;
; This page is declared while the hooks file is parsed — i.e. before every MUI
; page in the Tauri template — so it is the very first page, and it aborts
; itself immediately without creating a dialog (the same “skip a page with
; Abort” technique Tauri's own reinstall page uses). Doing the read here rather
; than in `NSIS_HOOK_PREINSTALL` matters: Tauri's “already installed” page, which
; follows, may run the previous version's uninstaller when the user picks
; “uninstall before installing”. That old uninstaller removes its own Run
; value, and a later read would then wrongly look like a clean install and
; silently turn autostart back on.
;
; Only plain strings defined in this file are referenced, because `PRODUCTNAME`
; and `UNINSTKEY` do not exist yet when NSIS parses this function. An existing
; installation is recognised by its own uninstaller binary in `$INSTDIR` (set by
; `.onInit` before the first page, including a restored previous location).
; Silent installs never call page callbacks and never need this value: they have
; no page and never create the entry (see `NSIS_HOOK_POSTINSTALL`).
Page custom AutostartCapturePage

Function AutostartCapturePage
  ReadRegStr $0 HKCU "${AUTOSTART_RUN_KEY}" "${AUTOSTART_VALUE}"
  IfFileExists "$INSTDIR\uninstall.exe" autostart_previous_install
    ; Clean install: the checkbox starts checked.
    StrCpy $AutostartCheckboxState 1
    Goto autostart_state_ready
  autostart_previous_install:
    ${If} $0 == ""
      StrCpy $AutostartCheckboxState 0
    ${Else}
      StrCpy $AutostartCheckboxState 1
    ${EndIf}
  autostart_state_ready:
  Abort
FunctionEnd

!macro NSIS_HOOK_PREINSTALL
  nsExec::Exec 'taskkill /IM svyaz-node.exe /F'
  Pop $0
  Sleep 700

  ; A manual upgrade can leave the child running after taskkill. Never kill
  ; a standalone node by name. Pass the path as data, outside PowerShell code.
  ${If} ${FileExists} "$INSTDIR\svyaz-server.exe"
    System::Call 'kernel32::SetEnvironmentVariableW(w "SVYAZ_INSTALL_SIDECAR", w "$INSTDIR\svyaz-server.exe") i.r0'
    ${If} $0 == 0
      Abort "Не удалось определить путь локального узла."
    ${EndIf}
    ; A 32-bit process cannot inspect MainModule of a 64-bit server.
    StrCpy $0 "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
    ${If} ${FileExists} "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
      StrCpy $0 "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
    ${EndIf}
    nsExec::Exec /TIMEOUT=15000 `"$0" -NoLogo -NoProfile -NonInteractive -Command "\
      $$ErrorActionPreference = 'Stop'; \
      foreach ($$p in [Diagnostics.Process]::GetProcessesByName('svyaz-server')) { \
        try { $$null = $$p.Handle; $$path = $$p.MainModule.FileName } catch { continue }; \
        if ([string]::Equals($$path, $$env:SVYAZ_INSTALL_SIDECAR, [StringComparison]::OrdinalIgnoreCase)) { \
          try { $$p.Kill() } catch { if (-not $$p.HasExited) { exit 1 } }; \
          if (-not $$p.WaitForExit(5000)) { exit 1 } \
        } \
      }; exit 0"`
    Pop $0
    System::Call 'kernel32::SetEnvironmentVariableW(w "SVYAZ_INSTALL_SIDECAR", p 0)'
    ${If} $0 != 0
      Abort "Не удалось остановить локальный узел. Закройте $INSTDIR\svyaz-server.exe и повторите установку."
    ${EndIf}
    ; A process we could not inspect must never be killed. Check write access
    ; before replacing the client (GENERIC_WRITE, share all, OPEN_EXISTING).
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\svyaz-server.exe", i 0x40000000, i 7, p 0, i 3, i 0, p 0) p.r0'
    ${If} $0 == -1
      Abort "Файл $INSTDIR\svyaz-server.exe занят или недоступен для записи. Установка прервана."
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p r0)'
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; The URL scheme is needed in every install mode: a setup link can arrive
  ; long after the installer finished.
  WriteRegStr HKCU "${DEEP_LINK_PROTOCOL_KEY}" "" "URL:Svyaz setup link"
  WriteRegStr HKCU "${DEEP_LINK_PROTOCOL_KEY}" "URL Protocol" ""
  WriteRegStr HKCU "${DEEP_LINK_PROTOCOL_KEY}\shell\open\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" "%1"'

  ; Windows Firewall: allow the default HTTP port on private networks only.
  ; Delete the previous rule first so upgrades stay idempotent; the
  ; per-user installer usually has no elevation, and `netsh` errors are ignored
  ; on purpose so a denied firewall change never aborts the installation.
  nsExec::Exec 'netsh advfirewall firewall delete rule name="Svyaz Node Server"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall add rule name="Svyaz Node Server" dir=in action=allow program="$INSTDIR\svyaz-server.exe" enable=yes protocol=TCP localport=8088 profile=private'
  Pop $0

  ; Silent (/S), passive (/P, the updater) and update (/UPDATE) installs never
  ; show pages, so there is no checkbox. They must preserve the user's choice:
  ; only rewrite the path of an entry that already exists, never create one.
  ; The passive updater (`/UPDATE /P /R`) never runs the previous uninstaller,
  ; so the value it should keep is always still in the registry here.
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    ReadRegStr $0 HKCU "${AUTOSTART_RUN_KEY}" "${AUTOSTART_VALUE}"
    ${If} $0 != ""
      WriteRegStr HKCU "${AUTOSTART_RUN_KEY}" "${AUTOSTART_VALUE}" '"$INSTDIR\${MAINBINARYNAME}.exe" ${AUTOSTART_FLAG}'
    ${EndIf}
  ${EndIf}
!macroend

; The page is declared from this hook because the Tauri template expands it
; right before `MUI_PAGE_FINISH` — after the files are installed, before
; “Готово”. `Abort` in the create callback keeps silent, passive and update
; installs free of any extra page and dialog.
!macro NSIS_HOOK_PREFINISHPAGE
  Page custom AutostartPageShow AutostartPageLeave

  Function AutostartPageShow
    ${If} ${Silent}
    ${OrIf} $PassiveMode = 1
    ${OrIf} $UpdateMode = 1
      Abort
    ${EndIf}

    !insertmacro MUI_HEADER_TEXT "Запуск «Связи»" "Приложение может открываться автоматически при входе в Windows."

    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
      Abort
    ${EndIf}

    ${NSD_CreateLabel} 0 0 100% 24u "Выберите, как «Связь» должна вести себя при входе в Windows."
    Pop $0

    ${NSD_CreateCheckbox} 0 32u 100% 24u "Запускать «Связь» автоматически при входе в Windows"
    Pop $AutostartCheckboxHwnd
    ${If} $AutostartCheckboxState = 1
      ${NSD_Check} $AutostartCheckboxHwnd
    ${EndIf}

    ${NSD_CreateLabel} 12u 54u -12u 32u "Приложение запустится тихо: значок в трее, сообщения и звонки приходят, окно не открывается."
    Pop $0

    nsDialogs::Show
  FunctionEnd

  Function AutostartPageLeave
    ${NSD_GetState} $AutostartCheckboxHwnd $0
    ${If} $0 == ${BST_CHECKED}
      WriteRegStr HKCU "${AUTOSTART_RUN_KEY}" "${AUTOSTART_VALUE}" '"$INSTDIR\${MAINBINARYNAME}.exe" ${AUTOSTART_FLAG}'
    ${Else}
      DeleteRegValue HKCU "${AUTOSTART_RUN_KEY}" "${AUTOSTART_VALUE}"
    ${EndIf}
  FunctionEnd
!macroend

; Keep the pre-uninstall hook empty: a future upgrade never runs the old
; uninstaller with data-deletion flags, and a manual uninstall still offers the
; standard Tauri “delete application data” checkbox (off by default).
!macro NSIS_HOOK_PREUNINSTALL
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Real uninstall only (`/UPDATE` keeps both the autostart and the scheme).
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "${AUTOSTART_RUN_KEY}" "${AUTOSTART_VALUE}"
    DeleteRegKey HKCU "${DEEP_LINK_PROTOCOL_KEY}"
    nsExec::Exec 'netsh advfirewall firewall delete rule name="Svyaz Node Server"'
    Pop $0
  ${EndIf}
!macroend
