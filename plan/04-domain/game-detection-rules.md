# 遊戲偵測與公共遊戲清單庫

## MVP 策略

第一版不以自動遊戲偵測作為核心。使用者可以自行建立遊戲，並為該遊戲選擇多個同步檔案與目錄。

這樣可以先支援：

- RPG Maker。
- Winlator 遊戲。
- mtool 使用情境。
- 任意使用者知道位置的存檔資料夾。
- 大檔案存檔。

## 使用者自訂同步目標

每個遊戲可有多個 sync target：

```text
Game A
  - www/save/
  - config.rpgsave
  - global.rpgsave
```

## 後期：公共遊戲清單庫

後期新增公共 metadata service，用來保存：

- 遊戲名稱。
- 遊戲別名。
- 遊戲引擎。
- 常見存檔位置。
- include / exclude patterns。
- 平台差異。
- 使用者提交的規則。

使用者可以透過遊戲名稱搜尋並套用建議設定。

## 初始內建規則

即使 MVP 不依賴自動偵測，也可內建少量 helper：

- RPG Maker MV / MZ：`www/save`、`*.rpgsave`。
- RPG Maker VX Ace：`Save*.rvdata2`。

這些只作提示，不自動套用。
