!macro NetcattyRemoveOwnedShellEntry ROOT ENTRY COMMAND EXPECTED
  ReadRegStr $R0 HKCU "${ROOT}\${ENTRY}" "NetcattyRustOwner"
  ${If} $R0 == "${BUNDLEID}"
    ReadRegStr $R0 HKCU "${ROOT}\${ENTRY}\${COMMAND}" ""
    ${If} $R0 == '${EXPECTED}'
      DeleteRegKey HKCU "${ROOT}\${ENTRY}"
    ${EndIf}
  ${EndIf}
!macroend

!macro NetcattyRemoveShellEntries ROOT
  !insertmacro NetcattyRemoveOwnedShellEntry "${ROOT}" "ssh" "shell\open\command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" --netcatty-shell-url=ssh $\"%1$\"'
  !insertmacro NetcattyRemoveOwnedShellEntry "${ROOT}" "telnet" "shell\open\command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" --netcatty-shell-url=telnet $\"%1$\"'
  !insertmacro NetcattyRemoveOwnedShellEntry "${ROOT}" "jms" "shell\open\command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" --netcatty-shell-url=jms $\"%1$\"'
  !insertmacro NetcattyRemoveOwnedShellEntry "${ROOT}" "Directory\shell\Netcatty" "command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" -- --open-terminal-path=$\"%1.$\"'
  !insertmacro NetcattyRemoveOwnedShellEntry "${ROOT}" "Directory\Background\shell\Netcatty" "command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" -- --open-terminal-path=$\"%V.$\"'
  !insertmacro NetcattyRemoveOwnedShellEntry "${ROOT}" "Directory\shell\NetcattyRust" "command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" -- --open-terminal-path=$\"%1.$\"'
  !insertmacro NetcattyRemoveOwnedShellEntry "${ROOT}" "Directory\Background\shell\NetcattyRust" "command" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" -- --open-terminal-path=$\"%V.$\"'
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Push $R0
    ReadRegStr $R0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${BUNDLEID}"
    ${If} $R0 == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" --hidden"
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${BUNDLEID}"
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${BUNDLEID}"
    ${EndIf}
    !insertmacro NetcattyRemoveShellEntries "Software\Classes"
    !insertmacro NetcattyRemoveShellEntries "Software\${BUNDLEID}\ShellClasses"
    Pop $R0
    ClearErrors
  ${EndIf}
!macroend
