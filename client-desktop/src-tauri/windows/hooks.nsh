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

Var ClearCatalogCache

!macro NSIS_HOOK_PREUNINSTALL
  ; 保持 mutex 到解除安裝程序結束。
  !insertmacro SAVEHUB_REQUIRE_EXIT
  ; Tauri 預設會遞迴刪除兩個應用程式資料夾，連同 client.db 的復原紀錄與備份。
  StrCpy $ClearCatalogCache $DeleteAppDataCheckboxState
  StrCpy $DeleteAppDataCheckboxState 0
  ${If} $ClearCatalogCache = 1
  ${AndIf} $UpdateMode <> 1
    MessageBox MB_OK|MB_ICONINFORMATION "只清除遊戲清單快取。設定、備份與復原紀錄會保留。要刪除已搬移的舊備份，請在 SaveHub 設定中另行確認。" /SD IDOK
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $ClearCatalogCache = 1
  ${AndIf} $UpdateMode <> 1
    Delete "$LOCALAPPDATA\${BUNDLEID}\catalog-cache\catalog-*.json"
    RMDir "$LOCALAPPDATA\${BUNDLEID}\catalog-cache"
  ${EndIf}
!macroend
