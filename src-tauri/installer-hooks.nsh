; Tauri keys NSIS installations by product name. Use the previous per-user
; uninstaller before registering PageHub's shortcuts and native host.
!macro NSIS_HOOK_PREINSTALL
  ReadRegStr $4 HKCU "Software\catchlinger\CatchLinger" ""
  ReadRegStr $5 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CatchLinger" "UninstallString"
  ${If} $4 != ""
  ${AndIf} $5 == '$\"$4\uninstall.exe$\"'
  ${AndIf} ${FileExists} "$4\catchlinger-desktop.exe"
    !insertmacro CheckIfAppIsRunning "$4\catchlinger-desktop.exe" "CatchLinger"
    ClearErrors
    ExecWait '"$4\uninstall.exe" /S _?=$4' $0
    ${If} ${Errors}
    ${OrIf} $0 != 0
    ${OrIf} ${FileExists} "$4\catchlinger-desktop.exe"
      Abort "Could not upgrade CatchLinger. Close it and run the PageHub installer again."
    ${EndIf}
    Delete "$4\uninstall.exe"
    RMDir "$4"
    SetOutPath $INSTDIR
  ${EndIf}
!macroend

; Clients can restart a helper immediately after shutdown. Stage the new
; image beside it and rename the old image even if it is still running.
!macro InstallPageHubHelper name
  Delete "$INSTDIR\${name}.old.*"
  System::Call 'kernel32::GetCurrentProcessId() i .r1'
  System::Call 'kernel32::CopyFileW(w "$INSTDIR\pagehub-desktop.exe", w "$INSTDIR\${name}.new", i 0) i .r0'
  ${If} $0 == 0
    Abort "Could not prepare ${name}. Check available disk space and write permissions."
  ${EndIf}

  StrCpy $2 20
  ${Do}
    ClearErrors
    ${If} ${FileExists} "$INSTDIR\${name}"
      Rename "$INSTDIR\${name}" "$INSTDIR\${name}.old.$1"
    ${EndIf}
    ${IfNot} ${Errors}
      Rename "$INSTDIR\${name}.new" "$INSTDIR\${name}"
      ${IfNot} ${Errors}
        Delete "$INSTDIR\${name}.old.$1"
        ClearErrors
        ${ExitDo}
      ${EndIf}
      Rename "$INSTDIR\${name}.old.$1" "$INSTDIR\${name}"
    ${EndIf}
    IntOp $2 $2 - 1
    ${If} $2 == 0
      Delete "$INSTDIR\${name}.new"
      Abort "Could not replace ${name}. Close the client using it and retry installation."
    ${EndIf}
    Sleep 250
  ${Loop}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Retain existing reading positions and preferences in the renamed WebView2 profile.
  ${If} ${FileExists} "$LOCALAPPDATA\tech.sxyicheng.catchlinger\EBWebView\*.*"
  ${AndIfNot} ${FileExists} "$LOCALAPPDATA\tech.sxyicheng.pagehub\EBWebView\*.*"
    CreateDirectory "$LOCALAPPDATA\tech.sxyicheng.pagehub"
    ClearErrors
    Rename "$LOCALAPPDATA\tech.sxyicheng.catchlinger\EBWebView" "$LOCALAPPDATA\tech.sxyicheng.pagehub\EBWebView"
    ${If} ${Errors}
      Abort "Close the running PageHub and MCP processes and retry to migrate reading preferences."
    ${EndIf}
  ${EndIf}
  DeleteRegKey HKCU "Software\Google\Chrome\NativeMessagingHosts\tech.sxyicheng.catchlinger"
  DeleteRegKey HKCU "Software\Microsoft\Edge\NativeMessagingHosts\tech.sxyicheng.catchlinger"
  Delete "$INSTDIR\catchlinger-native.json"
  Delete "$INSTDIR\cl-native.exe"
  !insertmacro InstallPageHubHelper "pagehub-native.exe"
  !insertmacro InstallPageHubHelper "pagehub-mcp.exe"
  FileOpen $0 "$INSTDIR\pagehub-native.json" w
  FileWrite $0 '{"name":"tech.sxyicheng.pagehub","description":"PageHub native capture","path":"pagehub-native.exe","type":"stdio","allowed_origins":["chrome-extension://kdifiohjoggipnfbbhkhlkdkomaekajj/","chrome-extension://phnicdbfpkjcbfgfbgijaaclmfncibdk/","chrome-extension://mfhkgglnbedlpdbiffbbcoohhfmnmplm/","chrome-extension://iekaipglnbnepjhmjlaloagidmhnlgoe/"]}'
  FileClose $0
  WriteRegStr HKCU "Software\Google\Chrome\NativeMessagingHosts\tech.sxyicheng.pagehub" "" "$INSTDIR\pagehub-native.json"
  WriteRegStr HKCU "Software\Microsoft\Edge\NativeMessagingHosts\tech.sxyicheng.pagehub" "" "$INSTDIR\pagehub-native.json"
  FileOpen $0 "$INSTDIR\pagehub-firefox.json" w
  FileWrite $0 '{"name":"tech.sxyicheng.pagehub","description":"PageHub native capture","path":"pagehub-native.exe","type":"stdio","allowed_extensions":["pagehub@sxyicheng.tech"]}'
  FileClose $0
  WriteRegStr HKCU "Software\Mozilla\NativeMessagingHosts\tech.sxyicheng.pagehub" "" "$INSTDIR\pagehub-firefox.json"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DeleteRegKey HKCU "Software\Google\Chrome\NativeMessagingHosts\tech.sxyicheng.pagehub"
  DeleteRegKey HKCU "Software\Microsoft\Edge\NativeMessagingHosts\tech.sxyicheng.pagehub"
  Delete "$INSTDIR\pagehub-native.json"
  DeleteRegKey HKCU "Software\Mozilla\NativeMessagingHosts\tech.sxyicheng.pagehub"
  Delete "$INSTDIR\pagehub-firefox.json"
  Delete "$INSTDIR\pagehub-native.exe"
  Delete "$INSTDIR\pagehub-mcp.exe"
  Delete "$INSTDIR\pagehub-native.exe.old.*"
  Delete "$INSTDIR\pagehub-mcp.exe.old.*"
!macroend
