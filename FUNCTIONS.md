# Functions and Special Forms Index

このファイルは `dlisp` の surface を素早く確認するための索引です。完全な source of truth ではありません。

関数名・引数・戻り値・例・JIT / AOT 対応を機械可読な形で調べるには [CLI の関数仕様](spec.md#関数仕様の取得) を参照。

## Source of truth
- special forms: `core/src/forms/registry.rs`
- builtins: `core/src/builtins/mod.rs`
- snapshot helper: `docs/ai/skills/dlisp-language-surface/scripts/extract-surface.sh`

## Special forms

定義と束縛:
- `defun`, `defvar`, `lambda`, `let`, `let*`
- 評価器の `lambda` とローカル `defun` が保持する値については [クロージャーが捕捉する束縛](spec.md#lambda) を参照。
- `defun` でローカル束縛を上書きすることはできない。`defvar` は初期化中に同じ名前が定義されても、先に確定した値を保つ。
- 初期化式のスコープ、リストの分割束縛と &rest の扱いは [束縛の仕様](spec.md#let--let) を参照。

制御:
- `if`, `cond`, `and`, `or`, `progn`, `do`, `when`, `unless`, `while`

反復:
- `dotimes`, `dolist`, `loop` / `recur`
- 反復変数を取り込んだ関数は作成した回の値を保つ。共有する状態の扱いは [束縛と状態の更新](spec.md#束縛と状態の更新) を参照。
- `recur` は同じ関数内の最内の `loop` で次の反復に進む。引数評価と例外の伝播、関数をまたぐ場合の制約は [制御の仕様](spec.md#制御) を参照。
- `dotimes` の回数には非負整数を指定する。それ以外の値は `try` で捕捉できるエラーになる
- `dolist` は List、Vector、nil を受け付ける。それ以外の値は `try` で捕捉できるエラーになる

評価と適用:
- `eval`, `apply`, `txn-apply`, `quote`, `macroexpand`, `load`, `require`
  - [ローカルモジュール](spec.md#ローカルモジュール実験機能)に登録する外部コールバックでは、JIT と AOT で引用式と一部の動的な式を `eval` できる。
- `import`, `export`（実験的な[ローカルモジュール](spec.md#ローカルモジュール実験機能)で関数、マクロ、スカラー定数を公開。モジュール内の `require` で同梱ライブラリの宣言を取り込める）
- `quote` の糖衣構文と改行の扱いは [言語仕様](spec.md#評価補助とメタプログラミング) を参照

高階操作（インタプリタ、JIT、AOT 共通）
- `map`, `filter`, `reduce`, `some`, `every`, `find`, `for-each`, `map-indexed`, `sort-by`, `update`, `map-keys`, `map-vals`
- `reduce-json-lines`, `map-json-lines`, `filter-json-lines`, `generate-json-lines` はファイルを 1 行ずつ集計・変換・抽出・生成する。[ストリーミングの仕様](spec.md#json-lines-のストリーミング)と[スコア集計例](example-lisp/stream_json_lines.lisp)を参照
- `reduce-csv`, `map-csv`, `filter-csv`, `generate-csv` と `reduce-tsv`, `map-tsv`, `filter-tsv`, `generate-tsv` は文字列のベクターを 1 レコードずつ処理する。[CSV と TSV の仕様](spec.md#csv-と-tsv-のストリーミング)と[抽出例](example-lisp/stream_delimited.lisp)を参照
- 全組み込み関数を JIT / AOT の直接呼び出しと高階操作に利用できる。使用例は[高階操作の仕様](spec.md#コレクションと高階操作)を参照

非同期と例外:
- `spawn`, `try`, `throw` — `try`/`throw` は interpreter / JIT / AOT 全経路で compile 対応(sentinel 伝播)。詳細は spec.md 制御の節

補足:
- `defmacro` は評価器で扱う。定義済みの関数本体はマクロを再定義しても再展開しない。詳しくは [評価モデル](spec.md#評価モデル) を参照。
- `defun` は標準ライブラリを読み込まずに、9 個以上の引数、トップレベルの `defvar` の参照、クロージャーの受け渡しを JIT で扱える。トップレベルの関数を Map のキーとして保存でき、再束縛後も関数引数やコレクションから選択する呼び出し先を検証できれば JIT を使う。
- 束縛には再代入できない。共有する状態の扱いは [束縛と状態の更新](spec.md#束縛と状態の更新) を参照。
- `defun` の JIT は、ヘルパーの引数を経由して変換できない関数値を返すと判定した呼び出しを本体の実行前に interpreter へ切り替える。詳細は spec.md の `defun` の節。

## Builtins

ローカルな状態の管理
- `local-cell` は引数なしで値を読み、1 引数で更新して新しい値を返す関数を作る。

算術:
- `+`, `-`, `*`, `/`, `%`, `mod`, `max`, `min`, `abs`, `pow`
- `abs` の整数オーバーフローは捕捉可能なエラー。`pow` は64ビット整数指数を保持する（詳細は [言語仕様](spec.md)）
- `+`, `-`, `*`, `/`, `%`, `mod` の型エラー・ゼロ除算・整数オーバーフローは全経路で try により捕捉できる。(+) は 0、(*) は 1

比較:
- `>`, `<`, `=`, `>=`, `<=`, `/=` — すべて Bool を返す(interpreter / JIT / AOT で同一) `/=` は同じ引数に対する `=` の結果を反転する。
- 数値は整数の精度を保って比較する。`=` は近似値を区別し、`min` と `max` は単項なら値をそのまま返し、複数の数値を比較するときは `sort` と同様に NaN をエラーとする（詳細は [言語仕様](spec.md)）。

表示と文字列化:
- `print`, `println`, `print-str`, `eprintln`, `format`, `str`

ファイルと OS:
- `tls-listen`, `tcp-listen`, `tcp-local-addr`, `tcp-accept`, `tcp-read-line`, `tcp-read-bytes`, `tcp-write-bytes`, `tcp-write`, `tcp-write-line`, `tcp-close` は全経路で利用できる
- `http-settings`, `http-pool`, `http-cancel` は標準ライブラリ内部で設定の反映、処理枠の管理、キャンセル待機を行う
- `http-timeouts` は待ち受けの各種期限をミリ秒で設定する。通常は標準ライブラリの設定マップを使う
- `http-shutdown` は受付を停止し処理中の通信に猶予を与える。`http-draining` は接続元のサーバーが終了処理中なら true を返す
- `http3-listen` は QUIC で HTTP/3 を待ち受ける
- `https-listen` は同一ポートで TCP の HTTPS と UDP の HTTP/3 を待ち受ける
- `http-alt-svc` は同時待ち受けの TLS 接続で広告するヘッダー値を返す。広告しない場合は nil
- `tls-listen`、`http3-listen`、`https-listen` の第 4 引数にクライアント CA ファイルを渡すと証明書認証が必須になる
- `http-negotiate`, `http2-next`, `http2-reply` は接続のプロトコル選択と HTTP/2 の受信・応答を扱う
- `http-body-open`, `http-body-next` は本文を分割して読み取る
- `http-stream-open`, `http-stream-write` はストリーミング応答に文字列やバイト列を追加する
- `websocket-read-part`, `websocket-write-part` はメッセージを分割して送受信する
- `websocket-open`, `websocket-read`, `websocket-write` は HTTP/1.1 Upgrade と HTTP/2・HTTP/3 の拡張 CONNECT でメッセージを送受信する
- `http-read-line`, `http-read-chunks`, `http-write-chunk` は HTTP の行とチャンクを扱う
- `string-byte-length` は文字列の UTF-8 バイト数を返す
- `read-file`, `write-file`, `read-line`, `read-stdin`, `file-exists?`, `is-dir?`, `is-file?`, `delete-file`, `list-dir`, `sh`, `exec`
- `path-join`, `path-parent`, `path-name`, `path-stem`, `path-extension`, `path-absolute?` はファイルを開かずにパスを組み立てたり分解したりする
- `convert-records` は CSV・TSV・JSON Lines を 1 レコードずつ相互変換する。「:filter」で行を絞り、「:cast」で列の型を変換する。「:transform」はセルを加工し、「:compute」は行から計算列を作る。最後に「:columns」で列を選んで並べ替え、「:rename」で出力名を変更できる。列名を使うときは「:header」を指定する。[相互変換の仕様](spec.md#レコードのストリーミング変換)と[実行例](example-lisp/convert_records.lisp)を参照
- `write-file` は HTTP 要求の内外で通常ファイルを一括置換する。Unix では保存先の親ディレクトリまで同期する。[強制終了時の回収と電源断への対応](spec.md#スクリプト引数と入出力)を参照。環境変数「DLISP_TRUSTED_WRITE_DEVICES」と「DLISP_TRUSTED_WRITE_REGISTRY」で通常ファイルと JSON Lines・CSV・TSV 出力の保存先を制限できる。再検証期限切れの登録は許可対象から外れる。未設定時は Unix の要求外で FIFO と文字デバイスに直接書き込む
- `read-file`, `write-file`, `read-line`, `read-stdin`, `file-exists?`, `is-dir?`, `is-file?`, `delete-file`, `list-dir`, `sh`, `exec` は全経路で利用でき、型・OS エラーは捕捉可能
- `read-line` は標準入力の次の行、`read-stdin` は標準入力の残り全文を返す
- `sh` と別名の `exec` は status・stdout・stderr を keyword キーとする map を返す。`read-file` の内容と `sh` の出力に NUL が含まれる場合は捕捉可能エラー

環境:
- `getenv`, `setenv`, `cwd`, `set-cwd`, `args`, `script-args`, `exit`, `sleep`。引数と例外は[スクリプト引数と入出力](spec.md#スクリプト引数と入出力)を参照。
- `args` は実行ファイル名を含むプロセス引数、`script-args` はアプリケーション引数のリストを返す

List:
- `list`, `not`, `car`, `first`, `cdr`, `rest`, `cons`, `append`, `reverse`, `sort`, `last`, `butlast`, `flatten`, `take`, `drop`, `zip`
- `zip` は複数の List / Vector を短い方に合わせて組み合わせ、List の List を返す

Vector:
- `vector`, `conj`
- `count` は List / Vector / Set の要素数、Map のキー数、文字列の文字数を返す。nil なら 0
- `nth` — List / Vector / nil の位置参照。無効な引数は全経路で捕捉可能なエラー。空リストをインデックスに渡した場合はエラー中に nil と表示

### Set
- `hash-set`, `set`, `set?`, `set-items`, `disj`。追加は `conj`、所属判定は `contains?` を使う

Map:
- `hash-map`, `assoc`, `keys` — compiled(JIT/AOT)対応
- `assoc` はキーと値の複数組をまとめて更新できる。同じキーには最後の値を使い、元のマップは変更しない。
- `get` — Map / Vector / Set の参照。キーが存在しない場合や、コレクションが nil または空リストの場合は省略可能な既定値を返す。全経路で利用可能
- `dissoc`, `vals`, `contains?`, `merge`, `select-keys` — 全経路で利用可能

String:
- `string-lines`, `string-split-whitespace` は行や空白で分割したリストを返す
- `string-split-once`, `string-strip-prefix`, `string-strip-suffix` は最初の区切りでの分割や接頭辞・接尾辞の除去に使う。一致しなければ nil を返す
- `string-length`, `substring`, `string-append`, `string-split`, `string-replace`, `string-upper`, `string-lower`, `string-trim`, `string-trim-left`, `string-trim-right`, `string-starts-with?`, `string-ends-with?`, `string-contains?`, `string-index-of`, `string->number`, `number->string`, `char-at`
- `substring` は文字単位で開始位置を含み、終了位置を含まない。引数の個数・型の誤りや範囲外の位置は try で捕捉できる
- `string-append` は引数がなければ空文字列を返す。引数に文字列以外の値があれば、引数が一つでもエラーになる
- `str` は各引数を文字列に変換し、区切りを入れず順に連結する。引数がなければ空文字列を返す
- `print` は引数を左から順に評価し、空白で区切って出力した後に改行し、nil を返す。引数がなければ改行のみを出力する。
- 文字列操作の引数の型エラーと `char-at` の負の添字は、インタプリタ、JIT、AOT のいずれでも try / catch で処理できる。

JSON
- `json-parse` は JSON 文字列を DLisp の値に変換し、`json-stringify` は対応する値を JSON 文字列に変換する。全経路で利用でき、変換エラーは例外処理で捕捉できる

Macro utils:
- `gensym`

Type / error:
- `nil?`, `error?`, `empty?`, `list?`, `number?`, `string?`, `symbol?`, `keyword?`, `vector?`, `map?`, `type-of`, `error-value`
- `error?` / `error-value` / `type-of`(error 値)は全経路 compile 対応
- `type-of` は真偽値・リスト・関数にそれぞれ 「bool」「list」「function」 を返す。`error-value` にエラー以外を渡すと try で捕捉できる例外になる。

SQLite
- `db-open`, `db-close`, `db-execute`, `db-query`, `db-transaction` でローカル DB の接続、更新、問い合わせ、一括処理を行う

Concurrency:
- `pmap` は並列度を指定してリストまたはベクターの各要素を並行処理し、結果を入力順に返す
- `task`, `task-timeout`, `task?`, `await`, `join`, `cancel`, `task-status` で結果を待つタスクを管理する
- `monotonic-ms`, `unix-ms`, `deadline-ms`, `remaining-ms` は時刻と期限をミリ秒単位で扱う
- `gc-root-count` は Rust 側が保持する明示的な GC ルートの数を返す。循環参照の回収時期によって変動する。メモリ使用量の測定には使えない
- `tcp-connect`, `http-fetch` は TCP、HTTP、HTTPS の接続を開始する。`http-format-headers` は応答用ヘッダーを検査して整形する
- `utf8-encode`, `utf8-decode` は文字列と UTF-8 バイトベクターを相互変換する
- `try-send`, `send-timeout`, `recv-timeout`, `select`, `chan-count` は [容量付きチャネルと期限](spec.md#並行実行) に対応する
- `chan`, `send`, `recv`, `try-recv`, `close`, `channel?`
- `atom`, `deref`, `reset!`, `atom?`
- `ref`, `ref?`, `txn-snapshot`, `txn-commit!`。複数セルの更新には下記の dosync を使う

channel は FIFO で、容量を省略すると無制限。満杯のとき send は空きを待ち、配送可否を真偽で返す。recv は closed + drained で nil、close は冪等。atom は参照セルで、deref で読み reset! で書き換える(新しい値を返す)。詳細は spec.md 並行実行の節

## Bundled stdlib

`(require "clojure")` は core も読み込む。[ローカルモジュール](spec.md#ローカルモジュール実験機能)内でも利用できる。JIT 関数から遅延シーケンスや変換を返せる。プロトコルとマルチメソッドはトップレベルで宣言し、JIT 関数から呼び出せる。[仕様](spec.md#clojure-モジュール)と[実行例](example-lisp/clojure.lisp)を参照。

- 遅延列の生成と参照には `lazy-seq`, `lazy-cons`, `lazy-seq?`, `realized?`, `iterate`, `repeat`, `repeatedly`, `lazy-map`, `lazy-filter`, `seq`, `next`, `doall` を使う。`first`, `rest`, `cons`, `map`, `filter`, `take`, `drop`, `reduce` も遅延列を受け付ける。
- `(map f)`, `(filter pred)`, `(take n)`, `(drop n)` はトランスデューサーを返す。`mapping`, `filtering`, `taking`, `dropping` も同じ変換を作る。`transduce`, `sequence`, `into` で適用し、`completing`, `reduced`, `reduced?`, `ensure-reduced`, `unreduced` で完了処理と途中終了を扱う。
- `defprotocol`, `extend-type`, `extend-protocol` で型ごとの実装を登録し、`satisfies?`, `protocol-type` で確認する。
- `defmulti`, `defmethod` で値ごとの処理を定義し、`methods`, `get-method`, `remove-method` で調査・削除する。JIT での `deref` の利用範囲は [マルチメソッド](spec.md#マルチメソッド) を参照。`derive`, `underive`, `isa?`, `prefer-method` は親子関係と優先順位を扱う。

`(require "cluster")` で [ノード間 RPC と運用監視](spec.md#ノード間-rpc-と運用監視) を読み込む。

- `rpc-call`, `rpc-dispatch`, `cluster-handler` で RPC 呼び出し、振り分け、HTTP 経由のヘルスチェックと計測値取得を行う
- `service-registry`, `service-register!`, `service-discover`, `service-remove!`, `discovery-methods` で期限付き登録と探索を行う
- `metrics`, `counter-add!`, `gauge-set!`, `log-json` で計測と構造化ログ出力を行う

`(require "core")` で同梱標準ライブラリを一度だけ読み込む。

`(require "./lib/foo.lisp")` は正規化後のパスが同じファイルを一度だけ読み込む。読み込みに失敗した場合や中断した場合は再試行できる。相対 path は呼び出し元ファイルのディレクトリ、REPL では current working directory を基準に解決する。

`(require "db")` で [SQLite と永続キュー](spec.md#sqlite-と永続キュー) を読み込む。

- `with-db`, `db-query-one` で接続の後始末と単一行の取得を行う
- `queue-init!`, `enqueue!`, `queue-claim!`, `queue-ack!`, `queue-nack!` でジョブを登録、取得、完了、再配送する

`(require "supervisor")` で [タスクの監視と再試行](spec.md#タスクの監視と再試行) を読み込む。

- `supervise`, `supervisor-start`, `supervisor-status`, `supervisor-stop` で個別または複数のタスクを監視する
- `retry` で指定した条件に合う失敗だけを再試行する

`(require "http")` で HTTP サーバーとクライアントの関数を読み込む。

- `http-get`, `http-post`, `http-post-json` で外部サービスを呼ぶ。`http-read-json` は要求と応答のバイト列を JSON として読む。`http-json-response` は JSON 応答を作る

- 標準ライブラリの `websocket-select` と `websocket-protocol` はサブプロトコルを選択して応答に設定する。`websocket-deflate` は permessage-deflate の交渉を有効にする
- `http-native-worker-limit` は専用ワーカーのプロセス上限を返す。`http-set-native-worker-limit` は 1〜256 の整数で上限を変更する
- `http-reconfigure` は稼働中の待受ハンドルと変更分の設定マップを受け取る。`:native-workers` で専用ワーカーの利用枠をプロセス上限（環境変数 `DLISP_NATIVE_WORKERS`、既定 16）まで変更できる
- `http-request-timeout` は要求マップとハンドラー開始時からの期限をミリ秒で受け取る。0 で無効にできる
- `http-cancelled?`, `http-check-cancelled`, `http-cancellable-sleep` は要求マップを受け取り、終了猶予切れ・切断・期限切れの確認、例外送出、中断可能な待機を行う。ハンドラー内の `sleep`、`recv`、計算ループ、コレクション走査、JSON 変換、文字列分割・置換、ファイル読み書き、Unix の標準入力、TLS 設定読み込み、`sh` とネットワーク I/O の待機も[自動で中断される](spec.md#サーバー設定と終了処理)。`spawn` は子孫にもキャンセルを継承する。待機時間は第 2 引数にミリ秒で渡す
- `http-serve-with` は待受ハンドル、ハンドラー、[設定マップ](spec.md#サーバー設定と終了処理) を受け取る
- `http-serve`, `http-serve-stream`, `http-serve-one` は待受ハンドルとリクエストを処理する関数を受け取る。TLS では HTTP/2 と HTTP/1.1 を自動選択し、QUIC では HTTP/3 を使用する
- `http-read-request`, `http-response`, `http-chunked-response`, `http-write-response` はリクエスト読取、応答作成、応答送信用。対応範囲は [HTTP の仕様](spec.md#http) を参照

`test` module （`(require "test")` で読み込み、`dlisp --test FILE` では自動読み込み）:
- `(deftest name body...)` はシンボル名と1式以上の本体を持つテストを宣言する
- `(assert-eq expected actual)` は両辺を順に1回ずつ評価し、`=` で比較する
- `(assert-throws expr)` は式を1回評価し、捕捉できる例外が発生したことを検証する
- どちらの検証も成功時は `true`、失敗時は理由を文字列で送出する

`core` module:
- `with-task` は本体を抜ける際に子をキャンセルして終了を待つ。`sleep-until`, `after-ms`, `every-ms` は期限待ち、遅延実行、定期実行に使う
- `union`, `intersection`, `difference` は集合の和・積・差を返す
- `swap!` は Atom を関数で更新する。`dosync` は複数の Ref の更新をまとめて確定する。`(name ref)` で読み取り、`(name ref cell)` で更新用のセルも束縛する。低水準の `transact!` とあわせて [並行実行](spec.md#並行実行) を参照
- `inc`, `dec`, `identity`, `constantly`, `second`, `third`
- `comp`, `partial`, `complement`, `juxt`, `fnil` は関数の合成、部分適用、判定の反転、複数の結果の収集、欠損引数の補完に使う
- `for` は内包表記で Vector を作る。`doseq` は同じ束縛と条件で副作用を順に実行する。[注文集計の例](example-lisp/order_totals.lisp)を参照
- `zero?`, `positive?`, `negative?`, `empty-list?`
- `when-let`, `if-let` は真偽で分岐する。`when-some`, `if-some` は `nil` だけを欠損として扱う
- `get-in-or` は Map と Vector の入れ子を参照し、パスが存在しない場合だけ既定値を返す
- `index-by`, `frequencies-by`, `distinct-by` はキー関数で索引作成、出現数の集計、重複排除を行う
- `sum`, `sum-by`, `find-index`, `split-at`, `not-empty` は合計、位置検索、分割、空判定に使う
- `string-blank?`, `string-join` は空白判定と区切り文字付きの連結に使う。[JSON レポートの例](example-lisp/agent_report.lisp)を参照
- `read-lines` はファイルの各行をリストで返す。ファイルがなければ `nil` を返す
- `json-lines-parse`, `json-lines-stringify` は JSON Lines の文字列とレコード列を相互変換する。`read-json-lines`, `write-json-lines` はファイル用。[マニフェスト変換例](example-lisp/json_lines.lisp)を参照
- `match` — パターンマッチングマクロ。`(match expr (pattern body...)+)`。リテラル / 束縛 / `_` / `[p...]` (+ `&rest`、先頭に置くと列全体を束縛) / `{:k p}` (キー式を一度評価し、キーの存在と値のパターンを検査) / `(pat :when guard)` をサポートし、一致する節がなければ `nil`。詳細は `spec.md` の制御セクション
- `range` — `(range end)` / `(range start end)` / `(range start end step)`。非整数引数や step 0 は `nil`。内部 helper として `range-build`, `range-iter` も定義される
- コレクション: `member?`, `distinct`, `frequencies`, `group-by`, `merge-with`(2 map), `get-in`, `assoc-in`, `update-in`(unary f、パスは vector), `partition`, `interleave`（リスト・ベクターを混在可能、短い方で終了） — 全経路 compile 対応
- `mapcat` は変換した列を1段だけ連結し、`reduce-kv` は Map のキーまたは Vector の添字と値を使って集約する
- `error-data` は catch されたエラーをコード・メッセージ・型・元の値を持つ Map にする
- `keep`, `keep-indexed`, `remove` は変換結果や条件で要素を選ぶ。`keep` 系は `nil` だけを除く
- `count-while`, `take-while`, `drop-while`, `split-with` は先頭から条件を満たす範囲を扱う
- `zipmap` はキーと値の列から Map を作る。[JSON の集計例](example-lisp/collection_pipeline.lisp)を参照
- `partition` の幅は正の整数に限る。0、負数、整数以外を渡すと、空のコレクションでも `try` で捕捉できるエラーになる
- `assoc-in` と `update-in` は空でないキーパスを必要とする。空パスでは再帰や更新関数の呼び出しを行わず、`try` で捕捉できるエラーになる
- `thread-first-step`, `thread-last-step`
- Threading macros: `->`, `->>`, `as->`, `some->`, `some->>`
- `cond->` と `cond->>` は条件ごとに変換を選ぶ。`doto` は各呼び出しに同じ値を渡して元の値を返す
