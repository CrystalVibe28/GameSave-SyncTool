package io.savehub.android

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp

@Composable
fun SavePathGuide(
  hasAuthorizedRoot: Boolean = false,
  rootRevoked: Boolean = false,
  onOpenEngineSuggest: (() -> Unit)? = null
) {
  var expanded by rememberSaveable { mutableStateOf(false) }
  Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
    if (onOpenEngineSuggest != null) {
      OutlinedButton(onClick = onOpenEngineSuggest, modifier = Modifier.fillMaxWidth()) {
        Text("依引擎自動建議存檔位置")
      }
      GuideBody(
        when {
          rootRevoked -> "遊戲庫授權已失效：可先開啟引導並重新授權，未授權前不會探查本機資料夾。"
          hasAuthorizedRoot -> "唯讀比對已授權遊戲庫內的引擎標記與 Winlator／mtool 結構，列出具體路徑、依據與歧義；只供預覽確認，不自動綁定或同步。"
          else -> "請先授權遊戲庫資料夾，即可依清單引擎規則掃描並建議存檔位置；未授權前不會探查裝置目錄。"
        }
      )
    }
    TextButton(onClick = { expanded = !expanded }, modifier = Modifier.fillMaxWidth()) {
      Text(if (expanded) "收合 Winlator / mtool 選路引導" else "展開 Winlator / mtool 選路引導")
    }
    if (!expanded) return
    GuideHeading("依引擎自動建議與手動退路")
    GuideBody("授權遊戲庫後，可點「依引擎自動建議存檔位置」，或在個別目標的「指定位置」畫面使用建議功能。系統只讀取已授權目錄內的必要項目，比對自架 NAS／內建規則中的引擎標記（如 RPG Maker MV、MZ、VX Ace 及已核准規則）與 Winlator／mtool 常見結構。")
    GuideBody("每次建議都會列出具體相對路徑、判斷依據、可能歧義與重疊提醒，必須由你預覽並勾選確認才會建立或綁定（且維持未連結狀態，不自動同步）。若引擎未收錄、存檔留在 Winlator 容器內部 C: 槽或外掛改寫了位置，系統不會猜測虛構路徑，請依下方手動退路自行瀏覽指定。")
    GuideHeading("使用步驟")
    GuideBody("1. 先關閉遊戲。把要同步的遊戲或存檔放到系統檔案選擇器看得到的共享儲存空間，不要放在其他應用的專用目錄。")
    GuideBody("2. 在本頁按「選擇資料夾」，用系統選擇器授權一個遊戲庫根目錄。建議選共享的 Games 目錄，或你實際存放遊戲的上層資料夾。")
    GuideBody("3. 新增遊戲後，在遊戲頁新增同步目標，再按「指定位置」，從已授權的遊戲庫內選取存檔資料夾或檔案。")
    GuideBody("4. 下載或還原需要寫入權限。若先前只授權讀取，請按「重新授權或更換」，選回同一資料夾並允許寫入。")
    GuideHeading("共享 Games 目錄")
    GuideBody("計劃建議的預設位置是內部儲存空間的 Games 資料夾，常見寫法如 /storage/emulated/0/Games。這只是建議，不是固定路徑。")
    GuideBody("實際位置依內部儲存、SD 卡或其他掛載點，以及 Android 版本與檔案選擇器顯示名稱而定。請以選擇器裡看得到、且能授權的資料夾為準。")
    GuideHeading("遊戲資料夾")
    GuideBody("每一款遊戲通常各自一個資料夾。請把遊戲庫根目錄設在這些遊戲資料夾的上層，再於遊戲頁把同步目標指到該遊戲裡真正存放存檔的子目錄或檔案。")
    GuideBody("不要把整個內部儲存根目錄、SD 卡根目錄或 Download 當成遊戲庫。Android 11 起，系統選擇器通常不允許授權這些位置。")
    GuideHeading("RPG Maker 適用例")
    GuideBody("許多 RPG Maker MV 本機部署會把存檔寫在遊戲資料夾內的 www/save，檔名常見 file1.rpgsave、global.rpgsave、config.rpgsave。")
    GuideBody("RPG Maker MZ 常見的是遊戲資料夾內的 save，副檔名常見 .rmmzsave。VX Ace 則常見遊戲資料夾內的 Save*.rvdata2。")
    GuideBody("外掛、封裝方式或執行器可能改寫存檔位置。請先在該遊戲實際產生一份存檔，再依出現的資料夾指定目標。以上只是提示，不會自動套用。")
    GuideHeading("Winlator")
    GuideBody("Winlator 以 Wine 容器執行 Windows 遊戲。官方說明未把所有遊戲的存檔固定在同一個 Android 路徑。")
    GuideBody("若遊戲或存檔只留在容器內部，其他應用通常無法用系統選擇器讀到。請在該容器的磁碟設定中，把共享儲存上的遊戲或存檔資料夾對應成容器磁碟，並讓遊戲改從該處讀寫。")
    GuideBody("磁碟代號、容器檔案管理員入口與預設對應會隨 Winlator 版本改變。對應完成後，回到 SaveHub 授權同一個共享資料夾，再指定存檔位置。")
    GuideHeading("mtool")
    GuideBody("MTool 官方 Android 教學寫明：在應用內以檔案管理器把遊戲解壓到 MTool/Games/，也可由電腦端傳送遊戲。支援的 Windows 引擎可改以 Winlator 啟動。")
    GuideBody("MTool/Games 在裝置上的完整路徑會隨安裝位置、共享儲存掛載與版本而不同。請用系統選擇器找到該 Games 資料夾或其上層，不要假設固定絕對路徑。")
    GuideBody("各遊戲的存檔可能留在該遊戲自己的資料夾內。若該遊戲是經 Winlator 啟動，請改依 Winlator 的共享磁碟對應來找存檔。")
    GuideHeading("SAF 授權限制")
    GuideBody("SaveHub 只透過 Storage Access Framework 請你挑選目錄，並保存可長期使用的授權。應用只能存取你選取的目錄樹，不需要、也不應授予「管理所有檔案」這類過廣權限。")
    GuideBody("Android 11 起，系統選擇器不能授權內部儲存根目錄、可靠 SD 卡根目錄與 Download；也不能從 Android/data 與 Android/obb 挑選檔案或目錄。本應用不要求 /Android/data 權限。")
    GuideBody("資料夾被移動、刪除，或系統收回授權後，需要重新選取原本的遊戲庫。不同檔案供應者對建立、覆寫與刪除的支援程度可能不同。")
  }
}

@Composable
private fun GuideHeading(title: String) {
  Text(title, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
}

@Composable
private fun GuideBody(text: String) {
  Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}
