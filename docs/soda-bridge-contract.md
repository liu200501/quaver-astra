# 汽水音乐 bridge 契约

本分支把 quaver-astra 改造成混合源客户端：默认仍用内嵌 QQ 音乐后端，用户可在
「设置 → 播放 → 音乐源」切换到汽水音乐。切换只改变 `backend.Client` 指向的
HTTP base，UI 与播放器代码不动。

## 数据流

```text
appui / player
   └─ backend.Client（QQ 或 Soda base）
        ├─ QQ 源：内嵌 Typhoeus-go，127.0.0.1:<随机端口>
        └─ Soda 源：本地 bridge，默认 127.0.0.1:<QQ 端口+1>
             └─ libresoda（Rust，汽水接口 / 取流 / 解密 / 扫码登录）
```

- Soda base 由 `backend.SodaBase` 推导：优先读配置 `Source.SodaBase`，
  否则取 QQ base 的 host 并把端口 +1。
- 配置 `Source.Current` = `qq`（默认）或 `soda`，切换后需重启应用。
- bridge 必须实现 `GET /health`（200 即视为就绪）。设置页会探测它并显示状态。

## 信封格式

bridge 复用 quaver-server 的 JSON 信封，所有响应（除音频流中继）都是：

```json
{"code": 0, "msg": "ok", "data": { ... }}
```

错误用非零 `code` 和/或 HTTP 4xx/5xx，`backend.Client` 会转成 `APIError`。

## 端点与 libresoda 映射

下面只列 bridge 必须实现的最小集合（能让 UI 正常启动、搜索、播放、看歌词）。
`backend.Client` 共 59 个方法，未列出的端点可先返回 `{"code":0,"data":{}}`
或空集合，后续增量补齐。

| 端点 | 方法 | 返回 data | libresoda 调用 |
| --- | --- | --- | --- |
| `/health` | GET | 任意 | 无 |
| `/login/status` | GET | `{"logged_in":bool}` | Cookie 是否非空 / `account` |
| `/login/logout` | POST | null | 清空 Cookie |
| `/login/qrcode/{channel}` | GET | `{"qr_type":"soda","identifier":string,"data":string,"img":string}` | `Soda::create_qr()` |
| `/login/qrcode/{channel}/status` | GET | `{"event":int,"done":bool,"error":string}` | `Soda::check_qr(key)` |
| `/user/me` | GET | `{"base_info":{"name":string,"avatar":string}}` | 账号信息 |
| `/stream/tiers` | GET | `{"max":int,"all_tiers":[...]}` | 固定档位表（见下） |
| `/search` | GET | `SearchResults`（见 `internal/backend/api.go:591`） | `search(keyword)` |
| `/song/{mid}/detail` | GET | `SongDetail` | `parse(id)` / 单曲详情 |
| `/stream/resolve` | POST | `Resolved`（见 `internal/backend/api.go:460`） | `get_download_info` / `download_resumable` |
| `/lyric/{mid}` | GET | `Lyric`（见 `internal/backend/api.go:369`） | `get_lyrics()` → LRC |
| `/user/liked` | GET | `SonglistDetail` | `collected_items` / 最近播放 |
| `/user/created-songlists` | GET | `{"playlists":[...]}` | `get_my_playlists()` |
| `/songlist/detail` | GET | `SonglistDetail` | `get_playlist_songs()` |
| `/cache/music/status` | GET | `MusicCacheStatus` | bridge 自己维护目录 |

### 档位表

汽水音质档位与 QQ 不同，bridge 需返回 quaver 能识别的 tier id。
建议映射（按 libresoda `quality_rank`）：

```text
hires(110) → 自定义 "hires"   无损(100) → "flac"
杜比(88)   → "dolby"          HQ(80)    → "640ogg"
320k(70)   → "320"            128k(50)  → "128"
```

`max` 取当前账号可用的最高档位；未登录时按免费流上限。

### 取流（最关键的适配点）

quaver 播放器把 `Resolved.path` 拼到 API base 后面直接当音频 URL
（`internal/appui/adapt.go:124`）。bridge 有两种实现方式：

1. **中继**：`/stream/resolve` 先调用 libresoda 下载/解密到本地缓存，
   返回 `{"path":"/stream/file/<token>","token":"..."}`，再由
   `GET /stream/file/{token}` 提供本地文件的 HTTP Range 服务。
   优点：播放器拿到的是稳定本地 URL；缺点：bridge 要自己管缓存与 Range。
2. **直连**：返回汽水 CDN 的 URL（明文 m4a）。仅免费曲目可行；
   加密流（VIP）必须先解密，不能直连。

推荐从方案 1 起步，先支持免费/试听流。VIP 整曲需要签名器
（`QISHUI_SIGNER_URL` + `QISHUI_SIGNER_TOKEN` + 设备指纹），未配置时
`get_download_info` 只会返回 30～60 秒试听片段 —— UI 应如实显示档位为试听。

### 搜索与签名器（实测结论）

libresoda 从 2026-11 起观察到：Android `/luna/search/*` 对未签名请求返回
空 body（或 `{"extra":{"empty_search":1}}`），PC `/luna/pc/search/all`
需要应用级签名（`x-helios` / `x-medusa`）。因此：

- 只配 Cookie（从 `cookie.txt` 或 `SODA_COOKIE` 读）能让 `/login/status`
  正确回报 `logged_in=true`，但**搜索仍会 500 / 空结果**。
- 要让汽水源真正可搜索，必须配置签名器（`QISHUI_SIGNER_URL` + `QISHUI_SIGNER_TOKEN`），
  由 libresoda 自动切换到 PC 搜索路径；没有签名器时只能按已知歌曲 ID
  取详情、歌词与流。

实测（2026-12）：签名器用 `sodahub-org/libmssdk` 自建即可，它并不逆向签名算法，
而是把用户自己客户端里的 `bdms.node` + `metasecml.dll` 包装成本地 `/sign` 服务，
生成 `x-helios` / `x-medusa`。这两个官方二进制不随仓库分发，需从本机汽水安装目录
复制到 `vendor/soda-music/`。流程：

```powershell
git clone https://github.com/sodahub-org/libmssdk.git D:\dev\libmssdk
# 复制 bdms.node / metasecml.dll 到 D:\dev\libmssdk\vendor\soda-music\
$env:LIBMSSDK_BDMS_MODULE='D:\dev\libmssdk\vendor\soda-music\bdms.node'
$env:LIBMSSDK_TOKEN='<本机随机强 token>'
node D:\dev\libmssdk\src\index.mjs selftest   # 应回 signOk=true
node D:\dev\libmssdk\src\index.mjs serve      # 默认 127.0.0.1:8899
# bridge 启动时带同一组 QISHUI_SIGNER_URL / QISHUI_SIGNER_TOKEN
```

接通后 `/search` 返回真实结果（不再 500 / 空 body），并可用搜索结果里的 `mid`
继续走详情、歌词、`/stream/resolve` 取流。签名服务等价于账号取流能力，必须只绑
`127.0.0.1` 并用强 Token，不要公网裸奔；Cookie 和 Token 都不要写进日志或提交。

bridge 的签名器配置来源优先级：`QISHUI_SIGNER_URL` / `QISHUI_SIGNER_TOKEN`
环境变量 > bridge 可执行文件同目录的 `signer.json`（`{"url":"...","token":"..."}`）。
应用自动拉起的 bridge 不带环境变量，因此把两值写进同目录 `signer.json` 即可让
搜索持续可用。该文件与 `cookie.txt` 都在 `.gitignore` 中，绝不提交。

### 登录（扫码）

应用登录页把 `/login/qrcode/{channel}` 的 `data` 字段当纯 base64 图片解码，
故 bridge 把 `img` 里的 data URL 去掉 `data:image/png;base64,` 前缀后放进 `data`。
扫码确认后 `/login/qrcode/{channel}/status` 返回 `done=true`，bridge 会把新的
登录态写回同目录 `cookie.txt`（只保留 5 个必要字段），重启后仍然有效。
未配签名器时扫码链路仍可用（Passport 登录不依赖应用级签名）。

**Cookie 会过期，注意识别**：`/login/status` 只看 Cookie 是否非空，过期时仍回报
`logged_in=true`（假象）；真正调用业务接口（如「我喜欢」）才会返回
`status_code=1000016 status_msg=登录状态已失效，请重新登录`。搜索靠签名器、
不校验登录态，所以 Cookie 过期时搜索照常可用，只有收藏/歌单等账号接口失效。
遇到账号接口报 1000016 时，用应用内汽水扫码重新登录即可刷新 `cookie.txt`。

「我喜欢」的实现对齐 sodam：官方把「我喜欢的音乐」当作一张 type==1 的系统歌单，
用 `get_user_playlists()` 找名字含「喜欢/收藏」的歌单，再 `get_playlist_songs(id)`
取曲目；**不是** `collected_items(["playable"])`（实测恒为空）。

### 歌词差异

汽水 `get_lyrics()` 返回逐字歌词后转 LRC，没有 QQ 的 QRC 逐字时间轴。
bridge 把 LRC 文本填进 `Lyric.lrc`，`qrc` 字段留空。UI 的逐字高亮会降级为
行级高亮，这是数据源限制，不是 bug。

## 构建与分发（GitHub Action）

Rust bridge 不在本地编译（本机没有 Rust 工具链）。CI 新增一个 job：

1. checkout（含 submodules）；
2. 安装 Rust stable；
3. `cargo build --release --manifest-path bridge/soda/Cargo.toml`；
4. 产物按目标平台命名，作为 artifact 随发布包分发；
5. 应用启动时按可执行目录同名查找并拉起 bridge（后续实现）。

bridge 只在用户选择汽水源时才需要；QQ 源用户完全不依赖它。

## 已知限制（本次增量）

- 这是混合源架构骨架：配置、路由、健康探测、设置页、契约文档已落地。
- bridge 的 Rust 实现、CI job、运行时拉起逻辑是下一阶段工作。
- QQ 独占功能（微云网盘、QQ 快速登录、音响力）在汽水源下不可用，
  相关 UI 应在 bridge 完整后按需隐藏，当前先保留（请求会落到 bridge 的空实现）。
- 许可证：本项目与 libresoda / SodaM 均为 AGPL-3.0，兼容。
