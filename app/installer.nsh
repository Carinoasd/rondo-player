; Rondo 自己的安裝步驟：安裝資料夾的權限、正常關閉、從 0.4.0 以前（裝給所有使用者）搬過來。
; installer.nsi 是 Tauri CLI 2.13.1 的範本，改過的地方標了「Rondo」。升級 CLI 時要重新比對。

Var OldDir      ; 裝給所有使用者的舊版在哪裡；沒有就是空的
Var OldWasOn    ; 舊版原本正在執行
Var Sid
Var Users       ; 正在使用某個檔案的程序數

!define FOLDERMARK "Folder" ; 登錄檔裡記著自己建立的安裝資料夾

; 有幾個程序正在執行這個檔案。別人的程序也算得到，不需要寫入權限。
!macro CountUsers path
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  StrCpy $Users 0
  System::Call 'RSTRTMGR::RmStartSession(*i .r1, i 0, w .r2) i .r0'
  ${If} $0 = 0
    Push "${path}"
    System::Call 'RSTRTMGR::RmRegisterResources(i r1, i 1, *w s, i 0, p 0, i 0, p 0) i .r0'
    ${If} $0 = 0
      System::Call 'RSTRTMGR::RmGetList(i r1, *i .r2, *i 0 .r3, p 0, *i .r4) i .r0'
      ${If} $0 = 0
      ${OrIf} $0 = 234
        StrCpy $Users $2
      ${EndIf}
    ${EndIf}
    System::Call 'RSTRTMGR::RmEndSession(i r1)'
  ${EndIf}
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

; 最多等 tenths 個 0.2 秒，等到沒有程序在用。
!macro WaitUnused path tenths
  !define W ${__LINE__}
  Push $R9
  StrCpy $R9 0
  wait_${W}:
    !insertmacro CountUsers "${path}"
    ${If} $Users <> 0
    ${AndIf} $R9 < ${tenths}
      IntOp $R9 $R9 + 1
      Sleep 200
      Goto wait_${W}
    ${EndIf}
  Pop $R9
  !undef W
!macroend

; 關掉 dir 裡的 Rondo 與它的 mpv。先請它自己存檔結束，不行才強制。
; 0.4.5 以前不認得 --quit，會跳出錯誤視窗等人按掉，所以直接問；沒有同意就不關。
!macro CloseApp dir
  Push $R7
  Push $R8
  !insertmacro CountUsers "${dir}\${MAINBINARYNAME}.exe"
  ${If} $Users <> 0
    StrCpy $R7 0
    StrCpy $R8 0
    GetDLLVersion "${dir}\${MAINBINARYNAME}.exe" $R7 $R8
    ${If} $R7 = 4
    ${AndIf} $R8 >= 0x50000
    ${OrIf} $R7 > 4
      DetailPrint "正在關閉 ${PRODUCTNAME}"
      ExecWait '"${dir}\${MAINBINARYNAME}.exe" --quit'
      !insertmacro WaitUnused "${dir}\${MAINBINARYNAME}.exe" 75
    ${ElseIf} $PassiveMode <> 1
      ${If} ${Cmd} `MessageBox MB_OKCANCEL|MB_ICONQUESTION "舊版 ${PRODUCTNAME} 還開著，更新前要先關閉。$\n$\n按「確定」會關閉它並繼續更新，正在播放的歌會停止。$\n按「取消」不會更新，舊版可以照常使用。" /SD IDOK IDCANCEL`
        SetErrorLevel 1
        Abort "沒有更新。關閉舊版後，再執行一次安裝檔就可以。"
      ${EndIf}
      nsis_tauri_utils::KillProcessCurrentUser "${dir}\${MAINBINARYNAME}.exe"
      Pop $R7
      !insertmacro WaitUnused "${dir}\${MAINBINARYNAME}.exe" 25
    ${EndIf}
  ${EndIf}
  Pop $R8
  Pop $R7
  !insertmacro CheckIfAppIsRunning "${dir}\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  !insertmacro WaitUnused "${dir}\mpv\mpv.exe" 50
  ${If} $Users <> 0
    MessageBox MB_ICONSTOP "mpv 還在執行，無法更新。請重新開機後再試。" /SD IDOK
    SetErrorLevel 3
    Abort
  ${EndIf}
!macroend

; 目前使用者的 SID，放進 $Sid
!macro UserSid
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  System::Call 'kernel32::GetCurrentProcess() p .r0'
  System::Call 'advapi32::OpenProcessToken(p r0, i 8, *p .r1)'
  System::Call 'advapi32::GetTokenInformation(p r1, i 1, p 0, i 0, *i .r2)'
  System::Alloc $2
  Pop $3
  System::Call 'advapi32::GetTokenInformation(p r1, i 1, p r3, i r2, *i .r2)'
  System::Call '*$3(p .r4)'
  System::Call 'advapi32::ConvertSidToStringSidW(p r4, *p .r2)'
  ; 用 &w200 讀會固定複製 400 個位元組，超過這塊記憶體，偶爾會當掉
  System::Call 'kernel32::lstrcpynW(w .r4, p r2, i 200)'
  System::Call 'kernel32::LocalFree(p r2)'
  System::Free $3
  System::Call 'kernel32::CloseHandle(p r1)'
  StrCpy $Sid $4
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

; 確認可以裝到 $INSTDIR：還不存在，或是自己以前建立的。其他情況一律不動它。
Function CheckFolder
  ; 使用者的資料（資料庫、封面、選過的配對）在這裡，程式絕對不能裝進去或裝在它裡面
  StrLen $0 "$LOCALAPPDATA\${PRODUCTNAME}\"
  StrCpy $1 "$INSTDIR\" $0
  ${If} $1 == "$LOCALAPPDATA\${PRODUCTNAME}\"
    MessageBox MB_ICONSTOP "$INSTDIR 是 ${PRODUCTNAME} 放資料的地方，請換一個資料夾。" /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
  System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR") i .r0'
  ${If} $0 = -1
    Return
  ${EndIf}
  IntOp $1 $0 & 0x410
  ReadRegStr $2 HKCU "${MANUPRODUCTKEY}" "${FOLDERMARK}"
  ${If} $1 = 0x10 ; 是資料夾，而且不是連到別處的連結
  ${AndIf} $2 == $INSTDIR
    ; 擁有者是自己、系統或管理員才算數
    !insertmacro UserSid
    System::Call 'advapi32::GetNamedSecurityInfoW(w "$INSTDIR", i 1, i 1, *p .r4, p 0, p 0, p 0, *p .r5) i .r0'
    ${If} $0 = 0
      System::Call 'advapi32::ConvertSidToStringSidW(p r4, *p .r6)'
      System::Call 'kernel32::lstrcpynW(w .r7, p r6, i 200)'
      System::Call 'kernel32::LocalFree(p r6)'
      System::Call 'kernel32::LocalFree(p r5)'
      ${If} $7 == $Sid
      ${OrIf} $7 == "S-1-5-18"
      ${OrIf} $7 == "S-1-5-32-544"
        Return
      ${EndIf}
    ${EndIf}
  ${EndIf}
  MessageBox MB_ICONSTOP "$INSTDIR 已經存在，而且不是 ${PRODUCTNAME} 建立的。請先把它改名或移走。" /SD IDOK
  SetErrorLevel 4
  Abort
FunctionEnd

; 建立安裝資料夾，一建立就只有自己、系統、管理員能寫。
; C:\ 底下的新資料夾平常會讓這台電腦的其他使用者修改裡面的程式。使用者自己選的位置不改權限。
Function MakeFolder
  ${If} ${FileExists} "$INSTDIR\*.*"
    Return
  ${EndIf}
  ${GetParent} $INSTDIR $0
  CreateDirectory $0
  StrCpy $4 $WINDIR 2
  ${If} $INSTDIR != "$4\${PRODUCTNAME}"
    CreateDirectory $INSTDIR
    WriteRegStr HKCU "${MANUPRODUCTKEY}" "${FOLDERMARK}" $INSTDIR
    Return
  ${EndIf}
  !insertmacro UserSid
  System::Call 'advapi32::ConvertStringSecurityDescriptorToSecurityDescriptorW(w "D:P(A;OICI;FA;;;$Sid)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)", i 1, *p .r0, p 0) i .r1'
  ${If} $1 <> 0
    System::Call '*(i 12, p r0, i 0) p .r2'
    System::Call 'kernel32::CreateDirectoryW(w "$INSTDIR", p r2) i .r1'
    System::Free $2
    System::Call 'kernel32::LocalFree(p r0)'
  ${EndIf}
  ${If} $1 = 0
    MessageBox MB_ICONSTOP "無法建立 $INSTDIR。" /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
  WriteRegStr HKCU "${MANUPRODUCTKEY}" "${FOLDERMARK}" $INSTDIR
FunctionEnd

; 找裝給所有使用者的舊版。
Function FindOld
  StrCpy $OldDir ""
  ReadRegStr $0 HKLM "${UNINSTKEY}" "Publisher"
  ReadRegStr $1 HKLM "${UNINSTKEY}" "UninstallString"
  ${If} $0 == "${MANUFACTURER}"
  ${AndIf} $1 != ""
    StrCpy $1 $1 -1 1
    ${GetParent} $1 $1
    ${If} ${FileExists} "$1\${MAINBINARYNAME}.exe"
    ${AndIf} $1 != $INSTDIR
      StrCpy $OldDir $1
    ${EndIf}
  ${EndIf}
FunctionEnd

; 請系統管理員權限移除舊版。成功時堆疊上是 1；使用者不同意或沒移除成功是 0，這時舊版還是完整的。
Function RemoveOld
  DetailPrint "正在移除 $OldDir"
  ClearErrors
  ExecShellWait "runas" "$OldDir\uninstall.exe" "/S"
  ${If} ${Errors}
    Push 0
    Return
  ${EndIf}
  ; 移除程式會換到暫存資料夾繼續做，要等到真的移除完
  StrCpy $0 0
  ${Do}
    ReadRegStr $1 HKLM "${UNINSTKEY}" "UninstallString"
    ${If} $1 == ""
    ${AndIfNot} ${FileExists} "$OldDir\${MAINBINARYNAME}.exe"
      ${ExitDo}
    ${EndIf}
    Sleep 200
    IntOp $0 $0 + 1
  ${LoopUntil} $0 > 300
  ${If} ${FileExists} "$OldDir\${MAINBINARYNAME}.exe"
    Push 0
  ${Else}
    Push 1
  ${EndIf}
FunctionEnd

; 已經裝在自己帳號裡的，更新時留在原處，不再問要裝到哪裡。
Function SkipFolderPage
  ReadRegStr $0 HKCU "${UNINSTKEY}" "UninstallString"
  ${If} $PassiveMode = 1
  ${OrIf} $0 != ""
    Abort
  ${EndIf}
FunctionEnd
