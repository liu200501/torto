package org.tortotech.torto

import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.tortotech.torto.core.WereadShelfItem

/** 微信读书：扫码或 Cookie 登录、书架/搜索、下载导入与进度回传。 */
@Composable
internal fun WereadSheet(onDismiss: () -> Unit, onImported: () -> Unit) {
    val context = LocalContext.current
    val core = remember { NativeRuntime.core(context) }
    val scope = rememberCoroutineScope()
    var status by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var signedIn by remember { mutableStateOf(false) }
    var account by remember { mutableStateOf("") }
    var cookie by remember { mutableStateOf("") }
    var qr by remember { mutableStateOf<org.tortotech.torto.core.WereadQr?>(null) }
    var items by remember { mutableStateOf<List<WereadShelfItem>>(emptyList()) }
    var query by remember { mutableStateOf("") }
    var downloading by remember { mutableStateOf<String?>(null) }

    fun refreshStatus() {
        scope.launch {
            busy = true
            try {
                val auth = core.wereadStatus()
                signedIn = auth.signedIn
                account = auth.account.ifEmpty { auth.vid }
                if (signedIn) {
                    status = "已登录，正在同步书架…"
                    items = core.wereadShelf()
                    status = "书架共 ${items.size} 本"
                } else status = "尚未登录，可扫码或粘贴 Cookie"
            } catch (e: Exception) { status = "读取登录状态失败：${e.message}" }
            busy = false
        }
    }

    LaunchedEffect(Unit) { refreshStatus() }
    LaunchedEffect(qr?.uid) {
        val uid = qr?.uid ?: return@LaunchedEffect
        while (true) {
            delay(1500)
            try {
                val poll = core.wereadPollQr(uid)
                when (poll.status) {
                    "confirmed" -> { qr = null; status = "登录成功"; refreshStatus(); break }
                    "waiting" -> status = poll.message.ifEmpty { "等待扫码确认…" }
                    else -> { qr = null; status = poll.message.ifEmpty { "二维码已过期，请重新获取" }; break }
                }
            } catch (e: Exception) { status = "查询扫码状态失败：${e.message}" }
        }
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("微信读书") },
        confirmButton = { TextButton(onClick = onDismiss) { Text("关闭") } },
        text = {
            Column(Modifier.heightIn(max = 520.dp).verticalScroll(rememberScrollState())) {
                if (busy) { LinearProgressIndicator(Modifier.fillMaxWidth()); Spacer(Modifier.height(8.dp)) }
                if (status.isNotEmpty()) { Text(status); Spacer(Modifier.height(8.dp)) }
                if (!signedIn) {
                    Button(enabled = !busy, onClick = {
                        scope.launch {
                            busy = true
                            try { qr = core.wereadStartQr(); status = "请用微信扫码并在手机上确认" }
                            catch (e: Exception) { status = "获取二维码失败：${e.message}" }
                            busy = false
                        }
                    }) { Text("获取登录二维码") }
                    qr?.let { code ->
                        Spacer(Modifier.height(8.dp))
                        val bitmap = remember(code.uid) { BitmapFactory.decodeByteArray(code.png, 0, code.png.size) }
                        if (bitmap != null) Image(bitmap.asImageBitmap(), "微信读书登录二维码", Modifier.size(220.dp).align(androidx.compose.ui.Alignment.CenterHorizontally))
                        Text("手机微信扫一扫，并在手机上确认登录")
                    }
                    Spacer(Modifier.height(12.dp))
                    OutlinedTextField(cookie, { cookie = it }, label = { Text("或粘贴网页版 Cookie") }, modifier = Modifier.fillMaxWidth())
                    Spacer(Modifier.height(8.dp))
                    Button(enabled = !busy && cookie.isNotBlank(), onClick = {
                        scope.launch {
                            busy = true
                            try { val auth = core.wereadImportCookie(cookie.trim()); signedIn = auth.signedIn; cookie = ""; if (signedIn) refreshStatus() else status = "Cookie 无效或已过期" }
                            catch (e: Exception) { status = "Cookie 登录失败：${e.message}" }
                            busy = false
                        }
                    }) { Text("使用 Cookie 登录") }
                } else {
                    Text("当前账号：${account.ifEmpty { "已登录" }}")
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(enabled = !busy, onClick = { refreshStatus() }) { Text("刷新书架") }
                        OutlinedButton(enabled = !busy, onClick = {
                            scope.launch {
                                busy = true
                                try { core.wereadLogout(); signedIn = false; items = emptyList(); status = "已退出登录" }
                                catch (e: Exception) { status = "退出失败：${e.message}" }
                                busy = false
                            }
                        }) { Text("退出登录") }
                    }
                    Spacer(Modifier.height(8.dp))
                    Row(verticalAlignment = androidx.compose.ui.Alignment.CenterVertically) {
                        OutlinedTextField(query, { query = it }, label = { Text("搜索书名或作者") }, modifier = Modifier.weight(1f))
                        Spacer(Modifier.width(8.dp))
                        Button(enabled = !busy && query.isNotBlank(), onClick = {
                            scope.launch {
                                busy = true
                                try { items = core.wereadSearch(query.trim()); status = "搜索结果 ${items.size} 条" }
                                catch (e: Exception) { status = "搜索失败：${e.message}" }
                                busy = false
                            }
                        }) { Text("搜索") }
                    }
                    Spacer(Modifier.height(8.dp))
                    items.forEach { book ->
                        Row(verticalAlignment = androidx.compose.ui.Alignment.CenterVertically) {
                            Column(Modifier.weight(1f)) {
                                Text(book.title, style = MaterialTheme.typography.titleSmall)
                                Text("${book.author.ifEmpty { "未知作者" }} · ${book.readProgress}%", style = MaterialTheme.typography.bodySmall)
                            }
                            TextButton(enabled = downloading == null, onClick = {
                                downloading = book.bookId
                                scope.launch {
                                    try {
                                        status = "正在下载《${book.title}》…"
                                        val report = core.wereadDownloadBook(book.bookId)
                                        status = if (report.alreadyExists) "《${report.title}》已在书架" else "已导入《${report.title}》（${report.chaptersImported} 章）"
                                        if (!report.alreadyExists) onImported()
                                    } catch (e: Exception) { status = "下载失败：${e.message}" }
                                    downloading = null
                                }
                            }) { Text(if (downloading == book.bookId) "下载中…" else "下载导入") }
                        }
                        HorizontalDivider()
                    }
                }
            }
        }
    )
}
