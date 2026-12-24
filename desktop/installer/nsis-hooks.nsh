; Tauri NSIS installer hooks for QuickCopy.

; Remove the per-user Explorer verbs the app registered on launch. Keep them
; during updates so they stay available until the next launch re-registers them.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegKey HKCU "Software\Classes\*\shell\QuickCopyCopy"
    DeleteRegKey HKCU "Software\Classes\Directory\shell\QuickCopyCopy"
    DeleteRegKey HKCU "Software\Classes\Directory\shell\QuickCopyPaste"
    DeleteRegKey HKCU "Software\Classes\Directory\Background\shell\QuickCopyPaste"
  ${EndIf}
!macroend
