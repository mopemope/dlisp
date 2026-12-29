# dlisp

Cranelift を使った JIT/AOT 対応の Lisp interpreter です。REPL 実行、スクリプト実行、ネイティブ実行ファイル生成を同じ workspace で扱います。

## Workspace
- `cli`: `dlisp` コマンド本体、REPL、ファイル実行、AOT compile サブコマンド
- `core`: parser、evaluator、special forms、builtins、JIT/AOT codegen
- `runtime`: AOT/JIT 実行時のランタイムと Boehm GC 連携
- `stdlib`: 最小の補助 crate

## Requirements
- Rust stable（Cranelift 0.138.1 は Rust 1.97.0 以上が必要）
- `cc`
- Boehm GC 開発パッケージ
- `pkg-config`、CMake、HTTPS テスト用の OpenSSL 3 以降の CLI

Ubuntu / Debian:

```bash
sudo apt-get install libgc-dev pkg-config build-essential cmake openssl
```

## Build / Run

Build:

```bash
cargo build --workspace
```

Run REPL:

```bash
cargo run --bin dlisp
```

同じセッションで関数を再定義できます。以下を順に入力すると、データを保持したまま `total` の結果が 20 から 30 に変わります。入力待ちの間も `spawn` したタスクは進みます。

```lisp
(defvar order {:qty 2 :tags #{:new :gift}})
(defun price () 10)
(defun total () (* (get order :qty) (price)))
(total)
(defun price () 15)
(total)
```

[集合と共有状態を使う例](example-lisp/inventory.lisp)ではマクロで在庫の移動を記述します。

式が行末で未完成なら `... ` プロンプトで入力を続けられます。複数行の入力は構文が完成した時点で評価され、履歴に 1 件として保存されます。継続中の `Ctrl-C` で入力を取り消せます。構文エラーや未完成のままの EOF では、入力内の行・列と該当箇所を標準エラー出力に表示します。ファイル実行と `compile` の構文エラーにはファイル名と位置が付きます。`require` やインタプリタの `load` で読み込んだファイルも同じ形式で診断します。

新しい入力の先頭で `\doc 名前` を使うと、種類と引数を確認できます。`\apropos 文字列` は名前の一部で検索します。

```text
🐕️> \doc map
special form: (map f coll)
🐕️> \apropos json-
json-parse
json-stringify
```

対話端末では名前の先頭部分を入力して Tab を押すと、現在の環境の名前と特殊形式を補完します。たとえば `interleave` は `(require "core")` の実行後に候補に加わります。文字列内、コメント内、継続入力中は補完しません。

Run a script:

```bash
cargo run --bin dlisp -- path/to/script.lisp
```

Split code across files with `require`:

```lisp
(require "./lib/math.lisp")
```

Compile to a native executable:

```bash
cargo run --bin dlisp -- compile path/to/script.lisp -o my_app
./my_app
```

出力先の既定値は、入力ファイル名から拡張子を取り除いた名前で、カレントディレクトリに作成されます。出力先が入力ファイルやコンパイル中に `import`・`require`・`load` で読み込んだソースと同じ場合はエラーになります。別の出力先を `-o` で指定してください。

Build the static runtime for AOT tests, then run all tests:

```bash
cargo build --locked -p dlisp_runtime
cargo test --workspace --quiet
```

## Clojure 風の機能を使う

`(require "clojure")` で遅延シーケンス、トランスデューサー、プロトコル、マルチメソッドを読み込みます。例えば、次の式は無限に続く整数列から正の数を3件だけ選び、各値に1を足します。

```lisp
(require "clojure")
(into [] (comp (filter positive?) (take 3) (map inc)) (iterate inc -1)) ; [2 3 4]
```

`target/debug/dlisp --explain-jit example-lisp/clojure.lisp` で[実行例](example-lisp/clojure.lisp)を試せます。標準出力に計算結果、標準エラーに `JIT readings: compiled` などのコンパイル結果が表示されます。イベントの種類と値の型に応じて表示を切り替える例も含みます。[関数一覧](FUNCTIONS.md#bundled-stdlib)と[評価規則](spec.md#clojure-モジュール)も参照してください。

ローカルモジュールでも `(require "clojure")` を使えます。例えば次の2ファイルを同じディレクトリに置き、`dlisp main.lisp` を実行します。

```lisp
;; readings.lisp
(require "clojure")
(defun readings ()
  (into [] (comp (filter positive?) (map inc) (take 3)) (iterate inc -1)))
(export readings)
```

```lisp
;; main.lisp
(import "./readings.lisp" :as sensor)
(print (sensor/readings)) ; [2 3 4]
```

この例では `map` などの拡張は `readings.lisp` の中だけで有効です。プロトコルとマルチメソッドの登録も各モジュールで独立しています。

## 別プロセスでジョブを受け渡す

[ワーカーの例](example-lisp/durable_worker.lisp) は同じマシンの SQLite ファイルにジョブを保存します。SQLite はビルドに含まれます。次の例では 1 回目のプロセスが登録し、2 回目のプロセスが取得して完了を記録します。

```sh
target/debug/dlisp example-lisp/durable_worker.lisp jobs.db order-1 Tea
target/debug/dlisp example-lisp/durable_worker.lisp jobs.db
target/debug/dlisp example-lisp/durable_worker.lisp jobs.db
```

新規ファイルなら順に `true`、`[order-1 Tea 1]`、`:idle` を表示します。同じ ID を再登録すると `false` が返ります。処理中にプロセスが停止すると 30 秒のリース期限後に再取得できます。実際の外部処理では重複実行に備えてください。

詳しくは [SQLite と永続キュー](spec.md#sqlite-と永続キュー) と [タスクの監視と再試行](spec.md#タスクの監視と再試行) を参照してください。

## ノードを登録して RPC を呼び出す

[サーバー](example-lisp/cluster_node.lisp)を起動し、別端末で[クライアント](example-lisp/cluster_client.lisp)に登録簿と呼び出し先の URL を順に渡します。この例では 1 ノードが両方を兼ねます。登録と削除を認証なしで公開するサンプルなので、ローカルで実行してください。

```sh
target/debug/dlisp example-lisp/cluster_node.lisp 127.0.0.1:8080
```

```sh
target/debug/dlisp example-lisp/cluster_client.lisp http://127.0.0.1:8080/rpc http://127.0.0.1:8080/rpc
curl http://127.0.0.1:8080/live
curl http://127.0.0.1:8080/ready
curl http://127.0.0.1:8080/metrics
```

クライアントは 30 秒間有効な登録を作り、探索した echo の応答 `[42]` と登録解除の結果 `true` を表示します。サーバーは標準エラーに JSON ログを出力し、echo_total を加算します。[仕様と制限](spec.md#ノード間-rpc-と運用監視)も参照してください。

## Lisp で HTTP サーバーを動かす

[http_server.lisp](example-lisp/http_server.lisp) は `(require "http")` で標準ライブラリを読み込み、4 ワーカーで接続を並行処理します。`GET /` は日本語のテキストを返し、`POST /echo` は受け取ったバイト列をそのまま返します。HTTP/1.1 の接続は既定で再利用し、`GET /chunks` は本文を 2 チャンクに分けて返します。[対応範囲](spec.md#http)も参照してください。

```bash
cargo build --workspace
target/debug/dlisp example-lisp/http_server.lisp 127.0.0.1:8080
```

別端末で GET とバイナリ POST を試せます。

```bash
curl -i http://127.0.0.1:8080/
printf 'a\000b' | curl -sS --data-binary @- http://127.0.0.1:8080/echo | od -An -tx1
# 61 00 62
```

`POST /size` は本文を分割して読み、合計バイト数を返します。通常の `/echo` は 64 KiB までです。HTTP/2 では同じ接続の別ストリームを処理しながらアップロードを受け取れます。

```bash
head -c 262144 /dev/zero | curl -sS -H 'Expect:' --data-binary @- http://127.0.0.1:8080/size
# 262144
```

`/ws` はテキストとバイナリをエコーします。ブラウザーの開発者ツールで試す場合はサンプルのトップページを開き、コンソールから接続します。

```js
const ws = new WebSocket("ws://127.0.0.1:8080/ws", ["echo.v1", "echo.v2"])
ws.onopen = () => ws.send("こんにちは")
ws.onmessage = event => { console.log(event.data); ws.close() }
```

サンプルではサーバーの優先順で `echo.v2`、次に `echo.v1` を選びます。接続後に `ws.protocol` で結果を確認できます。相手が対応していれば `/ws` と `/ws-stream` で permessage-deflate も使います。

### 別の DLisp プロセスから JSON を送る

上のサーバーを起動したまま、別の端末で実行します。[クライアント例](example-lisp/service_request.lisp) は期限付きタスクから JSON を POST し、応答のステータスと商品名を表示します。

```sh
target/debug/dlisp example-lisp/service_request.lisp http://127.0.0.1:8080/echo
```

`200` と `猫` が順に表示されます。[HTTP クライアント](spec.md#http-クライアント) と [結果付きタスク](spec.md#結果付きタスク) でオプションを確認できます。

### HTTP/3 で起動する

証明書と秘密鍵を用意し、UDP ポートを指定します。別の端末から HTTP/3 対応版の curl で確認できます。以下は localhost 用の証明書を使う例です。

```bash
target/debug/dlisp example-lisp/http_server.lisp --http3 127.0.0.1:8443 server.pem server.key
curl --http3-only --cacert server.pem https://localhost:8443/
```

AOT バイナリも同じ引数を受け取ります。秘密鍵の後にクライアント CA ファイルを指定するとクライアント証明書が必須になります。HTTP/3 上の WebSocket は拡張 CONNECT に対応するクライアントで `/ws` と `/ws-stream` を利用できます。

### TCP と UDP を同じポートで待ち受ける

`--dual` を指定すると TCP で HTTPS（HTTP/1.1 と HTTP/2）、UDP で HTTP/3 を受け付けます。両方のポートを開放してください。TCP 側の応答は `Alt-Svc` で HTTP/3 のポートを広告します。

```bash
target/debug/dlisp example-lisp/http_server.lisp --dual 127.0.0.1:8443 server.pem server.key
curl --http1.1 -i --cacert server.pem https://localhost:8443/
# Alt-Svc: h3=":8443"
curl --http3-only --cacert server.pem https://localhost:8443/
```

Lisp では `(http-serve (https-listen "127.0.0.1:8443" "server.pem" "server.key") reply)` のようにハンドラーを共有できます。

### 同時接続数、ワーカー数、タイムアウトを設定する

Unix ではサンプルは Ctrl+C または SIGTERM で新規受付を停止し、処理中の応答を待ちます。自分のサーバーでも次のように設定できます。

```lisp
(require "http")
(defun reply (request) (http-response 200 "ok"))
(defun main ()
  (let ((listener (tcp-listen "127.0.0.1:8080")))
    (http-shutdown listener "signals")
    (http-serve-with listener reply
      (hash-map :connections 12 :workers 8
                :io-timeout-ms 5000 :handshake-timeout-ms 5000
                :idle-timeout-ms 15000 :stream-timeout-ms 30000
                :shutdown-timeout-ms 10000))))
```

設定は待ち受けごとに指定します。`:connections` は接続枠、`:workers` は HTTP/2 と HTTP/3 のストリーム処理で共有するワーカー数です。HTTP/1.1 のハンドラーは接続枠で動きます。省略時の値と各期限の意味は [サーバー設定](spec.md#サーバー設定と終了処理) を参照してください。

OS 呼び出しや JSON 変換用の専用ワーカーはプロセス全体で既定 16 枠です。起動前に環境変数 `DLISP_NATIVE_WORKERS` で 1〜256 枠に変更できます。起動後も `(require "http")` を読み込めば、`(http-native-worker-limit)` で現在の上限を確認し、`(http-set-native-worker-limit 32)` で全サーバーの合計を 32 枠に変更できます。各サーバーで使える枠は `:native-workers` で指定します。例えば `(http-reconfigure listener (hash-map :native-workers 4))` で、そのサーバーの利用を最大 4 枠に制限できます。

起動後も、ハンドラーや管理用タスクから `(http-reconfigure listener (hash-map :connections 160 :workers 192))` のように変更できます。上限は各 224 です。変更したいキーだけを渡してください。上限を下げても処理中の接続や応答は維持されます。

シグナル登録は Unix の専用プロセス向けです。ほかの処理と同居する場合は登録を省略し、ハンドラーや別タスクから `(http-shutdown listener)` を呼べます。猶予を過ぎると通信を打ち切ります。ハンドラー内の通常の `sleep` と `recv` は、終了猶予切れ、クライアント切断の検知、リクエスト期限切れで中断されます。`loop/recur`、`while`、`dotimes`、`dolist` も自動でキャンセルを確認します。ハンドラーから `spawn` した処理にも、その子孫まで同じ期限とキャンセルが適用されます。応答終了時にも残った子タスクをキャンセルするため、応答後も続けたい仕事は要求の外で起動したワーカーにチャネルで渡してください。

`map` などのコレクション走査、JSON 変換、文字列の分割・置換、ファイルの読み書き、`sh` も[処理の区切りで中断できます](spec.md#サーバー設定と終了処理)。Unix では標準入力や FIFO の待機も中断できます。ファイル読み取りや JSON 処理で OS やライブラリの応答が遅い場合も、ハンドラーは完了を待たずにキャンセルを受け取れます。

`write-file` は HTTP 要求の外でも、通常ファイルへの書き込みを済ませてから、ファイルを一括で置き換えます。置き換え前にキャンセルを検出すると、元の内容が残ります。保存先には書き込み可能なディレクトリと通常ファイルを使ってください。Unix では保存先の親の読み取り権限も必要です。置換後は保存先のディレクトリまで同期し、強制終了時は監視プロセスが一時ファイルの削除を試みます。

監視側も停止した場合は、次回起動時に回収を試みます。新形式の記録では、保存先の親のデバイス番号か inode が異なる場合、記録を残して次回起動時に再確認します。旧形式の記録も、対象の一時ディレクトリを確認できたら起動時に同じ場所で新形式へ自動移行します。対象を確認できない旧記録は、親の入れ替わりを判別できないため残ります。

`XDG_STATE_HOME` の変更に備え、保存先の親を示すリンクを `$HOME/.local/state/dlisp/pending-writes` にも保存します。旧版の記録やホーム変更前の記録を回収するには、以前の状態ディレクトリを `DLISP_RECOVERY_STATE_DIRS` に絶対パスで指定してください（複数の場合はコロン区切り）。`/bin/sh`、`/bin/rm`、`/bin/rmdir` と、書き手がディレクトリロックを共有できる保存先を用意してください。[電源断に対する保証の条件と予約名](spec.md#スクリプト引数と入出力)も参照してください。

１回の反復が長い場合は、処理の区切りで `(http-check-cancelled request)` を呼ぶと、より早く中断できます。

`:request-timeout-ms` はハンドラー開始からの制限時間です。既定の 0 は無制限です。次の例では、通常は 2 秒、`/slow` では 5 秒に設定します。応答開始前に期限が切れると 504 を返します。

```lisp
(http-serve-with listener
  (lambda (request)
    (when (= (get request :target) "/slow")
      (http-request-timeout request 5000))
    (http-response 200 (recv results)))
  (hash-map :request-timeout-ms 2000))
```

ここで `results` は処理結果の文字列を受け取るチャネルです。ハンドラー内での本文読み取り、ストリーミング送信、WebSocket の通信待ちもキャンセルできます。HTTP/3 は応答開始前でもクライアントからの STOP_SENDING を検知し、該当するストリームのハンドラーだけを中断します。

### 応答と WebSocket のストリーミング

`GET /stream` は Lisp のコールバックからバイナリを順次送ります。HTTP/1.1 では chunked、HTTP/2 では DATA フレームを使います。

```lisp
(defun produce (out)
  (http-stream-write out "begin")
  (http-stream-write out [0 255])
  (http-stream-write out "end"))

(defun reply (request)
  (http-stream-response 200 produce))
```

`/ws` はメッセージ単位、`/ws-stream` は最大 16 KiB ずつエコーします。1 MiB を超える場合は `/ws-stream` を使います。どちらも HTTP/1.1 Upgrade と、TLS 上の HTTP/2 拡張 CONNECT に対応します。接続方式はクライアントの対応状況に依存します。[サンプル](example-lisp/http_server.lisp)の `echo-parts` に分割転送の例があります。

Ctrl-C で停止後、同じサンプルを AOT でも実行できます。アドレスを省略すると `127.0.0.1:8080` を使います。

```bash
target/debug/dlisp compile example-lisp/http_server.lisp -o /tmp/dlisp-http
/tmp/dlisp-http
```

### Keep-Alive、chunked 転送、HTTPS

次の例では curl が同じ接続で 2 回 GET します。続く POST では本文を chunked で送ります。

```bash
curl -v http://127.0.0.1:8080/ http://127.0.0.1:8080/chunks
printf 'hello' | curl -H 'Transfer-Encoding: chunked' --data-binary @- http://127.0.0.1:8080/echo
```

証明書チェーンと秘密鍵の PEM ファイルをアドレスの後に指定すると HTTPS になります。以下はローカル確認用です。鍵はリポジトリ外の一時ディレクトリに生成します。

```bash
tls_dir=$(mktemp -d)
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=localhost \
  -addext 'subjectAltName=DNS:localhost' -keyout "$tls_dir/key.pem" -out "$tls_dir/cert.pem"
echo "$tls_dir"
target/debug/dlisp example-lisp/http_server.lisp 127.0.0.1:8443 "$tls_dir/cert.pem" "$tls_dir/key.pem"
```

別端末で `tls_dir` に表示されたディレクトリを設定し、`curl --cacert "$tls_dir/cert.pem" https://localhost:8443/chunks` で検証します。AOT では同じ引数を `/tmp/dlisp-http` に渡します。AOT 用 AWS-LC の同梱設定を読み込むため、Cargo はリポジトリ内で実行してください。

### HTTP/2 とクライアント証明書認証

上の HTTPS サーバーは TLS の ALPN で HTTP/2 と HTTP/1.1 を選びます。HTTP/2 対応の curl で実際のバージョンを確認できます。

```bash
curl --http2 --cacert "$tls_dir/cert.pem" -i https://localhost:8443/chunks
```

クライアント証明書を必須にするには、信頼するクライアント CA の PEM ファイルを最後に渡します。サーバー証明書を検証するための CA と、クライアント証明書を検証するための CA は別々に指定できます。

```lisp
(require "http")
(defun reply (request) (http-response 200 "ok"))
(defun main ()
  (http-serve (tls-listen "127.0.0.1:8443" "server.pem" "server.key" "client-ca.pem") reply))
```

サンプルの起動引数も同じ順です。以下は証明書と鍵を用意した場合の例です。

```bash
target/debug/dlisp example-lisp/http_server.lisp 127.0.0.1:8443 server.pem server.key client-ca.pem
# AOT の場合
/tmp/dlisp-http 127.0.0.1:8443 server.pem server.key client-ca.pem
```

別の端末で接続します。

```bash
curl --http2 --cacert server-ca.pem --cert client.pem --key client.key https://localhost:8443/
```

## CLI

```text
dlisp
dlisp [--explain-jit] FILE [--] [ARG...]
dlisp [--explain-jit] -- FILE [ARG...]
dlisp --api [NAME]
dlisp --check FILE [--modules] [--format text|json]
dlisp --fmt FILE
dlisp --fmt-check FILE
dlisp --test FILE
dlisp compile FILE [OPTIONS]
```

Use `dlisp --api` for a JSON catalog or `dlisp --api reduce-kv` for one entry.
Each entry includes arguments, return type, an example, module and compilation
support. All registered builtins support direct calls and function values in JIT and AOT. Check
`compiled_function_value` for a callback such as `(map abs [-2 3])` and
`jit` or `aot` for a direct call such as `(abs -2)`.
See [agent_tools.lisp](example-lisp/agent_tools.lisp) for a runnable pipeline.
[agent_report.lisp](example-lisp/agent_report.lisp) groups JSON rows by ID,
keeps zero scores and reports missing scores. Run it with the bundled sample
or pass a file containing a JSON array of records with `id` and `score`.

```sh
dlisp --api sort-by
DLISP_DIAGNOSTICS=json dlisp example-lisp/agent_tools.lisp
dlisp compile example-lisp/agent_tools.lisp -o /tmp/agent-tools
DLISP_DIAGNOSTICS=json /tmp/agent-tools
```

On failure the JSON diagnostic goes to stderr. Application stdout stays separate.
AOT binaries retain the source path, line, column and UTF-8 byte range of
failing calls even when the source files are no longer present. This includes
resolved paths of imported and required files. Generated expressions can point
to their enclosing source form.
See the [diagnostic contract](spec.md#実行時の診断).

Run `dlisp --check report.lisp` to check the syntax of one UTF-8 file. It
skips macro expansion, module loading, evaluation and compilation. It creates
no logs, history or output files. Unresolved names and type errors can pass.
Text mode is silent on success and prints errors to stderr. Exit codes are
`0` for valid syntax, `1` for read or parse errors and `2` for usage errors.

For machine-readable output, `dlisp --check report.lisp --format json` writes
one JSON document to stdout. A successful check produces
`{"version":1,"file":"report.lisp","diagnostics":[]}`.
See the [diagnostic fields](spec.md#構文検査) for errors.
Use `dlisp --check ./-script.lisp` for a filename starting with a dash.

Add `--modules` to follow direct top-level imports recursively, for example
`dlisp --check main.lisp --modules --format json`. This checks local paths,
cycles, exports, alias conflicts and references inside imported modules.
The first module error (exit 1) points to the entry form and includes the
dependency path in the message. Imported modules can export functions,
macros and scalar constants. They can also use bundled declarations such
as `(require "core")` privately. See the [module example](spec.md#ローカルモジュール実験機能).
The check reads these declarations without running initializers or macros.
Entry expressions, entry-level `require` and `load`, and the syntax generated
by macros are outside the check.

Use `dlisp --fmt report.lisp` to preview formatted source on stdout.
To save a copy, redirect to a **different file**. A shell can truncate the
input before dlisp starts if you redirect to the original path.

```sh
dlisp --fmt report.lisp > report.formatted.lisp
dlisp --fmt-check report.formatted.lisp
```

Both modes parse one UTF-8 file without running it or writing to it.
The formatter keeps comments, string contents, reader prefixes and duplicate
map entries. It uses two spaces per nesting level and keeps existing line
breaks within forms. `--fmt-check` prints no source and exits with `0` for
formatted input or `1` if changes are needed. Both modes use `2` for usage
errors and `3` for invalid syntax or I/O errors.

For example, `dlisp report.lisp input.txt --verbose` passes `input.txt` and
`--verbose` to `(script-args)`. In this form, `dlisp` consumes one optional
`--` immediately after `FILE`.

Use `--` before `FILE` to run a script whose name begins with a dash. This form
passes every argument after `FILE` to `(script-args)`, including any `--`.
For example, `dlisp --explain-jit -- -script.lisp -- arg` passes `--` and `arg`.
A native executable returns all arguments following its executable name from
`(script-args)`.

`dlisp --explain-jit report.lisp` runs the script and writes a summary of
JIT compilation results to stderr before exit. The summary includes functions
compiled after a retry, reasons compilation was skipped or failed, and the reasons
observed when compiled functions fell back to the interpreter. For example,
a function that reads a variable declared later with `defvar` can appear as
`compiled after retry`. A `compiled` entry alone does not prove the function ran.
When a function is rebound, the JIT checks the current target before a call.
This includes callbacks passed as arguments or selected with `nth` or `get`.
Closures that share a mutable local keep seeing each other's updates across
JIT and interpreter calls. If a target needs the interpreter, for example
because it uses `eval`, the report can show an interpreter boundary.

Local closures can refer to themselves or each other. The evaluator checks
for unreachable cycles during evaluation, including cycles through shared JIT
variables. A saved callback keeps its bindings alive. See [the language
specification](spec.md) for collection timing and limits.

Place `--explain-jit` before the script file to enable the summary. The `exit`
builtin gives the summary up to 50 ms to finish, so a slow stderr reader can
receive a partial report.

To read JSON from stdin, put this in `json.lisp` and run
`printf '%s\n' '{"city":"東京"}' | dlisp json.lisp`. To read a JSON file,
pass `(read-file "input.json")` to `json-parse`.

```lisp
(defun main ()
  (let ((data (json-parse (read-stdin))))
    (print (json-stringify {"city" (get data "city")}))))
```

Compile options:

```text
-o, --output <OUTPUT>
-O, --optimize
    --release
    --linker <bfd|gold|lld|mold>
    --runtime <PATH>
    --explain-link
```

By default, `dlisp compile` uses the system linker selected by `cc`.
For example, `dlisp compile --release --linker lld app.lisp -o app`
passes `-fuse-ld=lld` to `cc`. The driver must support the option and
the requested linker must be installed. A failed link is reported as an error.

Use `--runtime path/to/libdlisp_runtime.a` to select a compatible runtime
archive explicitly. An invalid path stops compilation. Without this option,
a debug CLI with `--release` first checks the sibling release directory.
The CLI then searches beside the executable, in its parent directory, and
finally in the working directory's `target/debug` or `target/release`.
Each directory's named archive takes precedence over the newest hashed
archive under `deps`.

`--explain-link` prints the resolved absolute archive path, the profile
inferred from its directory (`debug`, `release`, or `unknown`) and the
linker request (`cc-default` unless selected explicitly) to stderr.
`DLISP_DIAGNOSTICS=json` suppresses this text to keep diagnostics machine-readable.
Relative runtime paths use the working directory before macro expansion.

### Running Lisp tests

Save the following as `math-test.lisp` and run `dlisp --test math-test.lisp`.

```lisp
(require "test")
(defun double (x) (* 2 x))

(deftest doubles
  (assert-eq 6 (double 3)))
(deftest rejects-text
  (assert-throws (double "three")))
```

**This executes code.** Use `--check` for syntax only. The runner starts a
fresh environment with the bundled `test` module already loaded. The explicit
`require` also makes the helpers available when loading this file in the REPL.
Top-level setup runs first, including any explicit imports. Only direct
`deftest` declarations in the selected file run, in source order. There is no
automatic call to `main`, directory search, dependency download or sandbox.

Each test has its own local scope and shares the suite's globals. A caught
failure is reported and the remaining tests run. Process termination such as
`(exit 1)` stops the runner. Exit codes are `0` for all tests passed, `1` for
failures or file/setup errors, `2` for incorrect usage and `3` for no tests.

## Runtime Notes
- REPL history: `~/.local/state/dlisp/history.txt`
- tracing のログは既定で `warn` 以上を `~/.local/state/dlisp/debug.log` に記録します。
- 詳細なログを出すには `RUST_LOG=debug cargo run --bin dlisp` を使います。
- `runtime/build.rs` で `gc` を link する
- interpreter 実行では `defun` の一部が JIT 化される。固定引数、`&rest`、自己再帰、相互再帰、`spawn` を含む関数が対象で、`spawn f arg...` は zero-arg thunk に lower して実行する
- JIT/AOT のファイル操作と `sh` は同期 I/O で実行する。JIT の I/O 待機中は interpreter の協調タスクも待機する

### OpenTelemetry

スクリプト実行と AOT バイナリは、送信先を指定したときだけ OTLP/HTTP でトレース、メトリクス、終了ログを送ります。ローカルの Collector で OTLP/HTTP を受け付ける場合は、次のように実行します。

```sh
OTEL_SERVICE_NAME=example OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318 dlisp app.lisp
```

トレースだけを送る場合は、共通の送信先を設定せず、`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=http://127.0.0.1:4318/v1/traces` を指定します。`OTEL_SDK_DISABLED=true` で一括停止できます。[計測対象と送信内容](spec.md#opentelemetry)も参照してください。

## Quick Example

```lisp
user> (+ 1 2 (* 3 4))
=> 15
user> (defun square (x) (* x x))
=> <user-func:square>
user> (square 5)
=> 25
```

## More Docs
- 言語の意味論: `spec.md`
- 特殊形式と組み込み関数の索引: `FUNCTIONS.md`
- AI / Skill 運用: `docs/ai/README.md`
- repo 内での最短探索ルール: `AGENTS.md`

### 仮想マシンでの電源断試験

CI は各 PR と main への push で `bash scripts/ci-power-loss.sh` を実行します。Ubuntu 24.04 のカーネルとモジュールを一時領域に展開し、必要なモジュールを依存順に `--module` で渡します。

手元では Linux x86_64 で QEMU（TCG）、cpio、strip、mkfs.ext4 を使います。virtio PCI・virtio block・ext4・devtmpfs を組み込んだカーネル、静的リンクの BusyBox、仮想 CPU で動く glibc、libgcc、Boehm GC の共有ライブラリを用意します。AOT のリンク時に使う起動オブジェクトも仮想 CPU 対応のものが必要です。

```sh
cargo build --workspace
cargo build --release -p dlisp_runtime
python3 scripts/verify-power-loss.py /boot/vmlinuz-linux --busybox /path/to/busybox --lib-dir /path/to/guest/usr/lib
```

JIT・AOT・リリース版 AOT ごとに、通常ファイルの置換と新規作成を別々の一時ディスクで試します。各操作の成功後に未同期の比較用データを書き、QEMU を強制停止します。同じディスクを再マウントし、対象ファイルの全バイトが一致し、比較用データだけが失われた場合に合格します。ゲストのメモリを失う状況を検証します。ホストや物理ドライブの電源は切りません。

CI ではさらに、各実行経路で公開直前に停止する試験を行います。手元でも上のコマンドに `--strace /path/to/guest/usr/bin/strace` を追加すると実行できます。ゲスト用の strace が依存する共有ライブラリを `--lib-dir` に用意してください。ホストの readelf で依存関係を読み取ります。

この試験に限り、renameat の直前で書き手を待たせ、一時ファイルと回収記録をゲストの sync でディスクに残します。再起動後に状態ディレクトリを変更し、保存先を別のマウントで覆った状態で一度起動してから、元の保存先に戻して再び起動します。回収記録が維持され、元の内容を保ったまま一時ファイルが削除されたことを確認します。同期前に失われた記録の復元は保証しません。

公開直前に止める JIT 試験では、終了時の `--explain-jit` を待てないため、`RUST_LOG=dlisp_core::jit_runner=trace` でコンパイル済み関数の呼び出しを確認します。再起動後は 2 回とも `--explain-jit` で確認します。

### ストレージの揮発性キャッシュを失う試験

試験用ディスクは `mkfs.ext4 -E lazy_itable_init=0` で作成し、ゲストの起動前に inode テーブルの初期化を済ませます。初期化をゲストに任せると、バックグラウンド処理が FLUSH を発行し、未同期の比較用データまで保存されることがあります。

CI では `--device-cache` も指定します。この試験は util-linux の `flock` を PATH から探してゲストに同梱します。必要なら `--flock /path/to/guest/usr/bin/flock` でゲスト用の実行ファイルを指定し、依存する共有ライブラリを `--lib-dir` に用意してください。QEMU の blklogwrites で、ゲストから仮想ストレージに届いた書き込みと FLUSH を記録します。全リクエストを再生した結果が停止時のディスクと一致することを確認し、最後の FLUSH 以降の書き込みをすべて失った状態で再起動します。

JIT・AOT・リリース版 AOT の新規作成と置換で、成功を返したファイルの全バイトが残ることを確認します。比較用に、ゲストのページキャッシュを経由しない未同期の直接書き込みも行います。この書き込みが停止時のディスクには存在し、再起動後には失われていることが合格条件です。

このモデルは FLUSH に従う揮発性ライトバックキャッシュを想定します。実機の電源操作は行いません。媒体の物理的な破損は検証範囲外です。

### 同期完了を誤って報告する装置

同じ書き込み履歴から、最初の FLUSH 以降は成功だけを返して永続化しなかった場合のディスクも作ります。再起動後に作成・置換が失われたことを確認し、別のディスクだけを許可して再試行を拒否できることを JIT・両 AOT で検証します。

同期直後の読み戻しでも装置内のキャッシュから読めるため、未知の装置が同期を守っているかはその場で判別できません。電源断試験や機器仕様を確認した上で、運用側で許可するブロックデバイスを指定してください。例として Linux で検証済みのファイルシステムだけを使う場合は次のように起動します。

```sh
DLISP_TRUSTED_WRITE_DEVICES="/dev/disk/by-uuid/${VERIFIED_UUID:?}" dlisp app.lisp
```

`VERIFIED_UUID` には検証済みの UUID を指定します。複数の装置を許可するときは、各ブロックデバイスの絶対パスをコロンで区切ります。未設定なら従来どおり、空文字なら拒否です。未承認の装置に対する `write-file` はファイルを公開する前に例外になります。ブロックデバイス番号と一致しない overlay やネットワーク上の保存先も拒否します。制限対象は `write-file` と、同じ書き込み処理を使う JSON Lines・CSV・TSV のファイル出力です。ログ、外部コマンド、削除操作などは対象外です。

### 実機試験の自動化

**試験用の Linux マシン全体を予告なく停止します。** データを失ってもよい専用機、独立した制御機、専用の電源ポートが必要です。実機操作は CI では実行しません。まずビルド済みのワークスペースで電源操作も SSH 接続も行わない試験を実行できます。

```sh
python3 scripts/lab-power-loss.py smoke
```

1. 試験機に同じリビジョンを配置し、上の手順で CLI と両 AOT ランタイムをビルドします。再起動後も同じ UUID の試験ボリュームを `/mnt/dlisp-power-lab` にマウントし、直下の `.dlisp-power-lab` に試験機の `/etc/machine-id` を記入します。事前にこの設定を永続化してください。SSH ユーザーには試験領域の書き込み権限が必要です。試験機では試験ボリュームと別の信頼できるストレージにホームディレクトリを置き、ボリュームに対応する `/dev/disk/by-uuid/` と一意で安定した `/dev/disk/by-id/` のリンクを用意してください。
2. 制御機でホスト鍵を確認済みの SSH 接続を用意します。電源装置に合わせた実行ファイルを制御機に用意し、`check MACHINE_ID` では専用ポートの割り当てを照合し、`cycle MACHINE_ID` では再照合してから装置側で自律的に電源を切断・復帰するサイクルを開始します。どちらも成功時には対象の ID だけを標準出力に出して終了コード 0 を返し、60 秒以内に完了させます。Shelly と NETIO 用のドライバーを同梱しています。
3. 制御機に次の形式の `lab.json` を作成し、各値を置き換えます。信頼できる設定とドライバーだけを使ってください。

```json
{
  "host": "dlisp-test-host",
  "machine": "試験機の32桁のmachine-id",
  "volume": "試験ボリュームのUUID",
  "checkout": "/opt/dlisp",
  "driver": "/opt/lab/power-driver"
}
```

4. 同じ機体に複数の制御機や設定を使わず、他の作業を止め、ポートと対象を確認してから制御機で実行します。JIT・AOT・リリース版 AOT の新規作成と置換で合計 6 回電源を切ります。

```sh
python3 scripts/lab-power-loss.py run lab.json --arm "$TEST_MACHINE_ID"
```

`TEST_MACHINE_ID` には試験機の ID を指定します。書き込み成功の応答を受けた後だけ電源サイクルを要求し、最大約 5 分間、起動 ID の変化を待ちます。復帰時は同じ機体とボリュームで試行ごとに異なる内容を全バイト照合します。検証に失敗した場合は中止して調査用に残ったファイルを保持します。検証成功後の片付けの失敗は区別して報告します。SSH と電源装置の遅延があるため、合格してもあらゆる電源断タイミングでの保証にはなりません。

#### Shelly の電源制御

専用ポートを持つ Shelly Gen2 以降の [Switch](https://shelly-api-docs.shelly.cloud/gen2/ComponentsAndServices/Switch/) に対応します。制御機には Digest 認証に対応した curl が必要です。HTTP を使うため、隔離した信頼できる管理ネットワークで固定 IPv4 アドレスを使ってください。試験機は通電時に自動起動するよう設定し、電源装置と制御機は切断対象から外してください。

- 装置で認証を有効にし、対象スイッチの名前を試験機の machine-id と同じ文字列に設定します。自動オン・オフやスケジュールなど、競合する操作は無効にします。
- 制御機の `lab.json` の `driver` に実行可能な `scripts/shelly-power.py` の絶対パスを指定します。次の例の値を実際の機器に合わせ、制御機の専用設定ファイルに保存します。`device` は Shelly のデバイス ID、`switch` は Switch コンポーネントの番号です。

```json
{
  "machine": "試験機の32桁のmachine-id",
  "device": "shellypro4pm-xxxxxxxxxxxx",
  "address": "192.0.2.10",
  "switch": 0,
  "netrc": "/home/operator/.config/dlisp/shelly.netrc"
}
```

`netrc` には該当アドレスだけの `machine 192.0.2.10 login admin password <パスワード>` を記入し、制御ユーザー所有・権限 0600 にします。設定と認証情報はリポジトリ外で管理してください。次の確認は電源を切りません。

```sh
export DLISP_SHELLY_CONFIG=/home/operator/.config/dlisp/shelly.json
/opt/dlisp/scripts/shelly-power.py check "$TEST_MACHINE_ID"
```

物理配線は別途確認してください。同じ環境で上記の `run` を実行すると、ドライバーは切断直前に機器・ポート名・通電状態を再確認し、10 秒後の復電を装置内で予約する `Switch.Set` を一度発行します。停止状態、タイマー、復電を確認できない場合は中止します。通信障害時は手動で状態を確認してください。

#### NETIO の電源制御

[NETIO JSON API](https://www.netio-products.com/files/M2M-HTTP-JSON_NETIO-API-protocol_v2-6_.pdf) の `/netio.json` と Short OFF に対応し、HTTPS で利用できる機種向けです。制御機の `lab.json` の `driver` には実行可能な `/opt/dlisp/scripts/netio-power.py` を指定します。制御機と電源装置への給電を維持し、試験機は復電後に自動起動させます。

- NETIO 側では JSON の読み書きに同じ専用の認証情報を設定してください。対象出力の名前は装置内で重複しないようにし、 `dlisp-` に試験機の machine-id の先頭 10 桁を付けたものにし、Short OFF の Delay を 10000 ミリ秒に設定します。物理配線とポートを照合し、他の自動操作を無効にしてください。
- 次の例を機器に合わせて制御機に保存します。`serial` は Agent.SerialNumber、`output` は対象の出力 ID です。`netrc` は上記と同じ形式の専用ファイルにします。固定 IPv4 アドレスに対して証明書を検証します。OS が信頼する CA を使う場合は `ca_file` を省略できます。

```json
{
  "machine": "試験機の32桁のmachine-id",
  "address": "192.0.2.10",
  "serial": "24A42C123456",
  "output": 2,
  "netrc": "/home/operator/.config/dlisp/netio.netrc",
  "ca_file": "/home/operator/.config/dlisp/lab-ca.pem"
}
```

```sh
export DLISP_NETIO_CONFIG=/home/operator/.config/dlisp/netio.json
/opt/dlisp/scripts/netio-power.py check "$TEST_MACHINE_ID"
```

`check` は状態を読み取ります。`cycle` は対象と通電状態を再確認し、装置で自動復電する Action 2 を一度だけ要求します。停止と復電を確認できない場合は中止します。通信障害時も命令を再送しません。

#### 試験結果によるストレージの登録と除外

実機用の `run` と期限到達後の `revalidate` では試験機の SSH ユーザーの `~/.local/state/dlisp/power-lab/devices.json` を自動更新します。初回の書き込み前に対象 UUID を許可対象から外し、その変更を同期します。6 ケースすべてで同じ機体・UUID・装置 ID、再起動、データの一致を確認すると登録します。試験の途中で失敗・中断した場合は除外された状態が続き、最初から再試験できます。最終登録の同期に失敗した場合は除外状態への復元を試みます。復元エラーや最終応答の喪失などで結果を確認できないときは、アプリで使用する前に登録内容を確認して再試験してください。他の UUID の登録は残ります。`smoke` と CI は実機の登録を変更しません。

試験機で同じユーザーとして起動するアプリに次を指定すると、登録結果が書き込みごとに反映されます。

```sh
DLISP_TRUSTED_WRITE_REGISTRY="$HOME/.local/state/dlisp/power-lab/devices.json" dlisp app.lisp
```

登録ファイルは所有者だけが読み書きできる信頼済みの場所に置き、試験ボリュームと分離してください。手動の `DLISP_TRUSTED_WRITE_DEVICES` も指定すると、両方で許可された保存先だけが使えます。試験機上の専用プローブは再試験のため対象 UUID だけを許可します。装置 ID の重複や複製がある環境では使わず、機器や構成が変わったら再試験してください。

#### 信頼済みストレージの定期再検証

**期限に達した試験機の電源を 6 回切ります。** 専用機でのみ使い、制御機と試験機を同じリビジョンに更新してください。制御機の `lab.json` に `"revalidate_days": 30` のように周期を 1〜3650 日の整数で追加し、次のコマンドを定期実行します。

```sh
python3 scripts/lab-power-loss.py revalidate lab.json --arm "$TEST_MACHINE_ID"
```

再起動直後の試験機の時計に依存しないよう、制御機の時計で合格時刻を記録し、最終合格から指定日数（1 日は 24 時間）を経過した登録済み装置だけを再試験します。**合格時刻のない旧登録は初回から対象**です。期限前、未登録、保留中、装置 ID 不一致なら電源操作を見送ります。開始直前に再判定し、試験途中に失敗した装置は自動再試行しません。原因を確認してから手動の `run` で再登録します。

`revalidate_days` を指定した `run` または登録済み装置に対する最初の期限判定で、周期を登録ファイルに保存します。従来の登録に周期を設定しない場合は無期限です。周期の短縮は次の判定で反映し、延長には再合格が必要です。設定を消すだけでは既存の期限は解除されません。

`DLISP_TRUSTED_WRITE_REGISTRY` を使うアプリは試験機の時計でも期限を確認します。制御機やタイマーが停止していても、期限に達した時点で書き込みを拒否します。合格時刻より古い時計も拒否するため、両方の機体で時刻を同期してください。再検証時には電源装置の確認前に登録を許可対象から外し、全件合格後に復帰させます。**次回試験が完了するまで書き込みが止まる時間があります。**

制御機で systemd ユーザータイマーを使う例を同梱しています。`/opt/dlisp` にチェックアウトし、`~/.config/dlisp/power-lab/` に `<machine-id>.json` と、使用するドライバーの `<machine-id>.netio.json` または `<machine-id>.shelly.json` を配置します。ユーザーサービスから SSH 鍵とドライバーを利用できることを確認し、試験用の時間帯に合わせてタイマーの `OnCalendar` とサービスの `--window` を調整してください。

```sh
mkdir -p ~/.config/systemd/user
cp scripts/systemd/dlisp-revalidate@.{service,timer} ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now "dlisp-revalidate@${TEST_MACHINE_ID:?}.timer"
```

既定の確認時刻は制御機の現地時刻で毎日 03:00 です。制御機がサスペンドから復帰すると遅れて起動する場合があるため、同梱サービスでは `--window 03:00-04:30` で時間外の起動を見送ります。各試験の書き込み前と電源サイクル要求前にも時間帯を確認し、04:30 以降なら中止します。発行済みの命令は取り消せません。制御機の時計を同期し、試験中はサスペンドさせないでください。手動で `--window` を省略した場合は時刻の制限がありません。ユーザーマネージャーの稼働が必要です。停止するには `systemctl --user disable --now "dlisp-revalidate@${TEST_MACHINE_ID:?}.timer"` を実行します。タイマーの停止では進行中の試験は中断されません。

#### 定期再検証の失敗通知

制御機で `revalidate` が失敗すると、機体、ボリューム、実行 ID、失敗段階、例外の種類、終了コードを含む JSON を標準エラーに出します。さらに `lab.json` に `"failure_hook": "/opt/lab/notify"` を追加すると、指定した実行ファイルの標準入力に同じ JSON を 1 回渡します。信頼できる絶対パスを指定してください。手動の `run`、合格、見送りでは失敗通知を送りません。通知処理は 10 秒で打ち切り、失敗しても元の試験の終了結果を保持します。

デスクトップ通知が使える制御機でのフック例です。

```python
#!/usr/bin/env python3
import json, subprocess, sys
event = json.load(sys.stdin)
subprocess.run(["notify-send", "dlisp 再検証失敗",
                f"{event['machine']} / {event['phase']} / {event['error']}"], check=True)
```

同梱の systemd サービスでは、タイムアウトやシグナルなどで試験プロセスが異常終了した場合も `ExecStopPost` が通知します。その場合の段階は `systemd`、実行 ID は未確定です。既存のサービスを更新したらユニットを再配置して `daemon-reload` を行ってください。制御機自体の停止、設定ファイルを読み取れない場合、通知先の障害時には配信できません。

#### 再検証期限の事前通知

制御機の `lab.json` に `"remind_days": 3` を追加すると、期限まで残り 3 日以内に入った最初の `revalidate` で事前通知します。1〜3650 日の整数を指定できます。未設定なら事前通知は無効です。制御機と試験機を同じ版に更新し、通知期間内に少なくとも一度は判定が走るよう、タイマーの実行間隔と時間帯を設定してください。

試験機が登録済みの周期と合格時刻から返した期限を使います。電源操作は行わず、`revalidation_due_soon` イベントを標準エラーと、指定した場合は `reminder_hook` の標準入力に JSON で出します。UTC の期限 `deadline`、残り秒数 `remaining_seconds`、機体・ボリューム・装置・実行 ID を含みます。期限に達した後は通常の再検証に進みます。失敗専用の `failure_hook` に事前通知は送りません。

同じ制御機の履歴 DB で、機体・ボリューム・装置・期限ごとに通知経路別の送信結果を管理します。送信済みの経路は省き、失敗した経路は期限前の次の判定で再試行します。送信中に制御機が停止した場合は 5 分後から再試行できるため、配信直後の中断では通知が重複する場合があります。履歴 JSON の `reminders` でその回の送信結果を確認できます。

#### Slack とメールへの通知

制御機の `lab.json` に必要な通知先だけを追加してください。次は期限の 3 日前から事前通知し、失敗通知も両方に送る設定例です。

```json
{
  "remind_days": 3,
  "slack": {
    "webhook_file": "/home/lab/.config/dlisp/slack-webhook"
  },
  "email": {
    "host": "smtp.example.org",
    "port": 465,
    "from": "lab@example.org",
    "to": "ops@example.org",
    "username": "lab@example.org",
    "password_file": "/home/lab/.config/dlisp/smtp-password"
  }
}
```

- Slack は [Incoming Webhook](https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks/) の HTTPS URL を使います。対応ホストは `hooks.slack.com` と `hooks.slack-gov.com` です。
- メールは接続時から TLS を使う SMTP（既定 465 番）で 1 宛先に送ります。認証不要のサーバーでは `username` と `password_file` を両方省略します。
- URL とパスワードは各ファイルに 1 行で保存します。制御ユーザー所有の非公開の通常ファイル（例 `0600`）を絶対パスで指定します。シンボリックリンクは使えません。
- 制御機に `scripts/power-notify.py` も配置してください。各送信は 10 秒で打ち切り、ほかの通知経路は引き続き試します。通知先の障害で試験結果は変更しません。

#### 電源断試験の履歴

制御機の `~/.local/state/dlisp/power-controller/history.sqlite3` に手動実行と定期再検証の結果を記録します。Python の sqlite3 が必要です。履歴は試験機や電源装置に接続せず、設定に一致する機体とボリュームの分を新しい順に JSON で表示します。既定は直近 20 件で、`--limit` には 1〜1000 を指定できます。

```sh
python3 scripts/lab-power-loss.py history lab.json
python3 scripts/lab-power-loss.py history lab.json --status failed --limit 10
python3 scripts/lab-power-loss.py history lab.json --run "$RUN_ID"
```

実行 ID、UTC 時刻、装置 ID、試験ごとのモード、操作、試行 ID、再起動前後の起動 ID、失敗した段階と例外の種類を記録します。`passed` は全件合格、`failed` は異常終了、`skipped` は再検証の見送りです。`incomplete` は実行中または制御機の停止などで結果が未確定です。再実行前に機器と登録状態を確認してください。出力には機体情報が含まれるので、履歴は制御ユーザーだけがアクセスできる場所で管理してください。

`--html` で単体 HTML を出力できます。外部通信や JavaScript は不要です。絞り込み後の件数、実行ごとの結果の推移を表示し、各行を開くと 6 ケースの進捗、失敗段階、再起動前後の起動 ID を確認できます。出力先も非公開の場所を使ってください。

```sh
umask 077
python3 scripts/lab-power-loss.py history lab.json --limit 50 --html > power-history.html
```
