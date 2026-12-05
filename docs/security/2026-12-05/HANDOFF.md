# 账号安全应急核查交接（步骤 1）

核查基线：`209f6086cb12b63c28007775f001ccbb35de0457`，分支 `kettu/volumesdata-dataideaprojectskirors`。用户已授权直接修补；本步负责核查，下一步实施修复和验证，最后独立复核。

## 事件判断与证据边界

用户确认异常属于本项目管理端或 API 凭据，并报告“不认识的成功调用或额度消耗”。这是需要优先处置的疑似凭据滥用线索，尚未取得原始日志，不能确认管理端被攻破、攻击者身份或具体入口。异常时间、生产地址、实际配置和部署版本仍未知。已询问这些信息，后续步骤应继续收集，但不应等待答案才修复代码。

`src/main.rs:222` 外层调用日志中间件在鉴权前执行；`src/request_log.rs:845` 只记录 `/v1/` 和 `/cc/v1/`，包括 401 请求，不记录 `/api/admin/` 操作。因此“有日志”不等于成功鉴权；陌生成功调用或上游额度消耗需要按时间、http_status、upstream_attempts、credential_id 和 kiro_credits 核对。credential_id 是上游账号编号，不能据此认定使用了哪个客户端密钥。当前记录也没有可信客户端来源和管理操作审计，无法从它单独归因。

工作树开始时干净；未发现本工作树、父目录或原项目 AGENTS.md。原项目只有未跟踪的 `.DS_Store`，未修改。工作树及原项目排除构建目录后的文件清单中未发现实际配置、凭据文件或调用日志数据库。没有读取生产实例、撤销真实凭据、部署或重启服务；没有删除日志、重写历史、切换分支、推送或创建 PR。仅复制原项目已有 admin-ui/dist 到本工作树被忽略的构建目录供 Rust 测试嵌入，复用原项目 target 缓存。

## 优先修复的已确认代码行为

### P0：API 密钥删除后仍可使用

位置：`src/admin/client_keys.rs:169`、`src/anthropic/middleware.rs` 中 `AppState.api_keys: Arc<[String]>`，以及 `src/admin/client_keys/tests.rs` 的 deletion 测试。删除只落盘，运行中鉴权继续使用启动快照。现有测试已实际验证 DELETE 成功后旧密钥调用 `/v1/models` 仍返回 200，重建路由后才返回 401。

利用前提：攻击者已经持有客户端密钥，管理员通过当前 UI/API 删除该密钥但未重启全部实例。影响：泄露密钥的滥用持续。UI 虽提示重启生效，仍不满足应急撤销要求。下一步使用共享、可更新的鉴权状态，让成功持久化后的撤销立即作用于 `/v1` 和 `/cc/v1`；考虑添加的密钥同步生效。持久化失败不能发布半完成状态，保留并发修订检查。已有在途请求的撤销语义需明确；不要声称已取消所有在途请求。验证删除后同一实例新请求立即 401，其他密钥仍可用，失败保存与并发编辑安全。

### P0：配置允许客户端密钥与管理员密钥相同

位置：`src/model/config.rs:455` 只校验字符，`src/main.rs:195` 只校验管理员密钥字符；两个鉴权组独立比较预期字符串。`src/admin/client_keys.rs:155` 仅管理 API 添加时拒绝复用，启动配置导入没有同等限制。

利用前提：部署配置实际复用了密钥，目前无法核实。影响：持有普通 API 密钥的人拥有全部管理权限。下一步对启动、配置载入及添加入口统一拒绝复用，并以合成配置验证启动失败且错误不回显秘密。未发现无密钥直接绕过现有中间件的证据。

### P1：弱密钥允许上线，管理鉴权无失败速率限制

位置：`src/common/auth.rs:10` 接受任意非空合法 ASCII（包括单字符），`src/admin/middleware.rs` 无失败限速或失败审计。API 请求并发限制位于鉴权之后，不能保护管理员密钥猜测。利用需要管理接口可达和可猜测密钥；高熵随机密钥不因此变得可猜。下一步加强新建/启动密钥策略，拒绝示例及明显弱值，采用安全随机生成；管理鉴权失败做有界限流和不含凭据的审计，避免永久锁死和信任任意 X-Forwarded-For。加入弱配置、限速、恢复和正确密钥的回归验证。

### P1：已有秘密文件的宽权限被保留

位置：`src/common/persistence.rs:29` 创建临时文件时为 0600，但随后复制原文件权限；凭据和配置共同使用它。`src/request_log.rs:462` 的 0600 仅影响新建日志数据库，不收紧已有文件。现有 `atomic_credentials_write_preserves_symlinks_and_permissions` 测试通过，明确保留 0640。

利用前提：同机用户/组具备目录访问权，且原配置、凭据或日志文件组/其他用户可读。影响：明文密钥与日志内容可读；若可写则还能篡改。下一步用专门的秘密文件写入策略拒绝或收紧不安全权限，注意符号链接、已有部署兼容性及 Windows ACL；保护 SQLite 主库和 WAL/SHM。不要通过删除旧日志解决问题。

## 其他攻击面与加固项

- 管理密钥无限期保存在 localStorage（`admin-ui/src/lib/storage.ts:4`）。同源恶意脚本、浏览器扩展或共享浏览器配置可读取；未找到可直接利用的前端 XSS。CSP 已限制脚本/连接同源，React 主要使用文本渲染。建议改为内存会话并清除旧持久存储，明确刷新后需重新登录；sessionStorage 仍不能抵御同源脚本。
- `/api/admin` 全部已注册路由统一鉴权；设置白名单不返回密钥；凭据状态返回掩码/哈希和去认证信息的代理地址；新建客户端密钥仅当次返回原文。认证响应已有 no-store/nosniff。未知字段/错误大多脱敏。
- region 限制为 DNS 标签，上游主机固定后缀；统一 HTTP client 禁用重定向、系统/环境代理并验证 TLS。8 项 HTTP client 测试通过，包括不转发认证头/秘密请求体、direct 绕过环境代理。没有证实普通 API 用户可指定任意目的 URL。管理员可添加带代理配置的凭据；远程 count_tokens URL 仅来自本地配置。这些属于特权网络配置面，应校验部署信任边界，不能报告为已证实的匿名 SSRF。
- 运行 HTTP 服务本身不终止 TLS；默认 host 为 loopback，但 compose 发布所有接口的 8990 端口。若直接 HTTP 暴露，密钥可被链路观察者获取。实际代理/TLS/防火墙情况未知，下一步不要把修改本地 compose 当成已保护生产。
- 调试 JSON 已按敏感字段和已知密钥脱敏；普通响应预览 `src/request_log/response.rs:44,86` 使用不同的启发式脱敏，并先截断再脱敏，可能遗漏不带标签的不透明秘密和边界情况。将此列为待补验证项，优先使用统一脱敏或减少默认内容存储；没有证实实际日志已包含密钥。`src/admin/settings.rs:93` 的类型反序列化错误经 storage_error 直接写 tracing，建议用固定错误避免畸形配置值进入进程日志。
- `.gitignore` 仅忽略根目录 config.json/credentials.json 等；compose 使用的 `config/` 和其他副本没有全面保护。`.dockerignore` 也仅排除确切根文件；Dockerfile 显式 COPY 范围使配置不直接进入最终镜像，但构建上下文仍应排除秘密目录、备份、日志和数据库。

## Git 历史和依赖核查

读取所有本地可达 refs：411 次提交、3476 个对象、1435 个 blob。使用私钥标记、AWS ID、常见供应商 token/JWT、敏感字段赋值和 URL 认证规则；只输出路径、行号、blob ID 和统计，不输出匹配值。命中赋值 1496 次、URL 认证 86 次、私钥标记 1 次；去重赋值候选为 42 个，复核为文档、示例或测试（示例中重复单字符值及私钥测试占位也已确认）。未确认真实有效秘密。没有执行高熵全覆盖扫描、远程 fetch、不可达对象/reflog、外部 CI/镜像/备份扫描，故不能声称没有泄露。`history-locations.json` 保留脱敏位置，不包含秘密值。

`cargo audit --json` exit 1，RustSec 数据库提交 `7720381ba9643c278c87f0a39c94c5e129d1522d`（2026-12-05），锁文件命中 31 条漏洞公告及额外 warning。`pnpm --dir admin-ui audit --json` exit 1，返回 64 项（26 high / 35 moderate / 3 low / 0 critical），不是 64 个可利用的管理接管漏洞。完整包名、锁定版本、修补范围、公告 ID 和锁文件 SHA-256 已放在 evidence-summary.json。

修复优先级：Rust TLS 栈、bytes、h2 和 bundled SQLite；然后前端 axios 与 Vite/构建链。cargo tree 确认 no-default-features 下 rustls 经 reqwest 启用、libsqlite3-sys 经 rusqlite bundled 启用，quinn-proto 不在当前目标启用树中；当前 macOS 默认目标也未启用 openssl，但 Linux 默认 native-tls 构建需单独核查。SQLite 公告需要恶意本地 DB/WAL 文件前提；若生产使用官方 Dockerfile 则是 no-default-features Rustls。Axios 只有浏览器同源 JSON 调用，Node HTTP/2/代理公告不能直接套用；Vite dev-server 漏洞需开发服务器可达，静态嵌入的生产 UI 不运行 Vite。扫描命中不证明事件归因。下一步按当前公告修补范围更新并重跑审计、构建和相关测试，不盲目将所有命中认定为远程利用。

## 本步验证

均为 `cargo test --locked --no-default-features <filter>`，合成凭据、本地路由/回环测试，无真实账号网络请求：

- common::auth::tests：6 passed。严格请求头、空/无效密钥、两组路由隔离、cookie/query 不认证。
- admin::client_keys::tests：6 passed。实际复现删除后仍 200；新建/冲突/错误脱敏。
- atomic_credentials_write_preserves_symlinks_and_permissions：1 passed。旧文件权限被保留、新文件 0600。
- http_client::tests：8 passed。代理和重定向凭据保护。

共 21 项通过；这不是全量测试或修复后验收。未改产品代码，本步只提交脱敏交接及证据。

## 生产处置和撤销清单（尚未执行）

1. 先保全可信时间范围内的反向代理访问/错误日志、容器日志、部署镜像摘要、配置和凭据文件元数据与受限副本、SQLite 主库及 WAL/SHM 一致性快照。不要把秘密内容粘贴到会话；不要直接启动应用打开原日志库，因为 LogStore::open 会更新 running 状态并清理过期记录。保存哈希及获取时间；生产证据尚未在本步取得。
2. 优先撤销/轮换管理 adminApiKey、旧 apiKey 和 apiKeys，包括管理端可新建的未知密钥。使用互不相同的强随机值，清理旧浏览器存储。当前基线必须让全部服务副本重启/重新载入后旧客户端密钥才失效；修复后的代码也必须实际部署到每个实例。限制管理入口至受控网络、确认 HTTPS，验证旧密钥得到 401。
3. 若发现管理员未授权变更、配置/凭据文件被读或攻击者访问主机，进一步轮换 Kiro API key、access/refresh token、SSO/OIDC client secret、代理密码及 count_tokens 服务密钥。撤销应在各发行方进行；本地删除凭据不等于发行方撤销，refresh 也不能保证全部旧会话失效。仅有普通 API 滥用目前不足以确认这些上游秘密已泄露。
4. 补充管理员成功/失败与敏感变更审计，使用非秘密标识关联客户端密钥，避免将原始头、正文、token、密码写日志；可信代理来源处理需专门设计。独立复核应覆盖撤销即时性、隔离、权限、错误脱敏与依赖可达性，核实最终报告区分本地代码、生产部署、发行方撤销。
