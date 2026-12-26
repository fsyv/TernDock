!macro TernDockRemoveOwnedShellEntry ROOT ENTRY COMMAND EXPECTED
  ReadRegStr $R0 HKCU "${ROOT}\${ENTRY}" "TernDockOwner"
  ${If} $R0 == "${BUNDLEID}"
    ReadRegStr $R0 HKCU "${ROOT}\${ENTRY}\${COMMAND}" ""
    ${If} $R0 == '${EXPECTED}'
      DeleteRegKey HKCU "${ROOT}\${ENTRY}"
    ${EndIf}
  ${EndIf}
!macroend

!macro TernDockRemoveShellEntries ROOT
  !insertmacro TernDockRemoveOwnedShellEntry "${ROOT}" "ssh" "shell\open\command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" --netcatty-shell-url=ssh $\"%1$\"'
  !insertmacro TernDockRemoveOwnedShellEntry "${ROOT}" "telnet" "shell\open\command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" --netcatty-shell-url=telnet $\"%1$\"'
  !insertmacro TernDockRemoveOwnedShellEntry "${ROOT}" "jms" "shell\open\command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" --netcatty-shell-url=jms $\"%1$\"'
  !insertmacro TernDockRemoveOwnedShellEntry "${ROOT}" "Directory\shell\TernDock" "command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" -- --open-terminal-path=$\"%1.$\"'
  !insertmacro TernDockRemoveOwnedShellEntry "${ROOT}" "Directory\Background\shell\TernDock" "command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" -- --open-terminal-path=$\"%V.$\"'
!macroend

; In-place updates may skip the old uninstaller. Only remove the exact
; Copilot CLI files shipped by TernDock, never a replacement or a junction.
!macro TernDockRemoveLegacyFile NAME SHA256
  nsExec::ExecToStack /TIMEOUT=15000 '"$SYSDIR\certutil.exe" -hashfile "$INSTDIR\copilot\${NAME}" SHA256'
  Pop $0
  Pop $1
  ${If} $0 == 0
    ${StrCase} $1 $1 "U"
    ${StrLoc} $0 $1 "${SHA256}" ">"
    ${If} $0 != ""
      Delete "$INSTDIR\copilot\${NAME}"
    ${EndIf}
  ${EndIf}
!macroend

; The NSIS template skips this read when the updater supplies /D=.
Var TernDockPriorInstallDir
!macro NSIS_HOOK_PREINSTALL
  ReadRegStr $TernDockPriorInstallDir SHCTX "${MANUPRODUCTKEY}" ""
  ClearErrors
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ${If} $TernDockPriorInstallDir == $INSTDIR
  ${AndIf} ${FileExists} "$INSTDIR\copilot\copilot.exe"
    Push $0
    Push $1
    System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR\copilot") i.r0'
    IntOp $0 $0 & 0x400
    ${If} $0 == 0
      !insertmacro TernDockRemoveLegacyFile "copilot.exe" "4BB0AA9C30D545C9099267B9B73D07629FB551BD086E4C94ABE65F87A69940F5"
      ${IfNot} ${FileExists} "$INSTDIR\copilot\copilot.exe"
        !insertmacro TernDockRemoveLegacyFile "LICENSE.md" "B9680937E10425BF19862908856C16ED274E6B81A1368BD62BE7A757EAB21628"
        RMDir "$INSTDIR\copilot"
      ${EndIf}
    ${EndIf}
    Pop $1
    Pop $0
    ClearErrors
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Push $R0
    ReadRegStr $R0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${BUNDLEID}"
    ${If} $R0 == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" --hidden"
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${BUNDLEID}"
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${BUNDLEID}"
    ${EndIf}
    ReadRegStr $R0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "TernDock TD Host (${BUNDLEID})"
    ${If} $R0 == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" --td-host"
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "TernDock TD Host (${BUNDLEID})"
    ${EndIf}
    !insertmacro TernDockRemoveShellEntries "Software\Classes"
    !insertmacro TernDockRemoveShellEntries "Software\${BUNDLEID}\ShellClasses"
    Pop $R0
    ClearErrors
  ${EndIf}
!macroend
