; 與 single-instance 外掛使用相同的 Windows mutex，避免安裝程式強制中止換檔。
!macro SAVEHUB_REQUIRE_EXIT
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "${BUNDLEID}-sim") p .r1 ?e'
  Pop $0
  ${If} $1 = 0
  ${OrIf} $0 = 183
    System::Call 'kernel32::CloseHandle(p r1)'
    MessageBox MB_OK|MB_ICONSTOP "請從通知區選擇「結束並停止同步」，等 SaveHub 完全結束後再試。" /SD IDOK
    Abort "未能確認 SaveHub 已結束，已停止安裝或移除。"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro SAVEHUB_REQUIRE_EXIT
  System::Call 'kernel32::CloseHandle(p r1)'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; 保持 mutex 到解除安裝程序結束。
  !insertmacro SAVEHUB_REQUIRE_EXIT
!macroend
