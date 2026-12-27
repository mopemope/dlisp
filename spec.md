# 言語仕様

このドキュメントは `dlisp` の評価モデルと意味論の要約です。特殊形式と組み込み関数の索引は `FUNCTIONS.md` を参照してください。

## Source of truth
- special forms: `core/src/forms/registry.rs`
- builtins: `core/src/builtins/mod.rs`
- evaluator: `core/src/interpreter.rs`
- behavioral tests: `core/tests/*.rs`, `cli/tests/integration_tests.rs`

## 値と truthiness
- `Integer`: 64-bit 整数
- `Float`: 64-bit 浮動小数点数
- `String`
- `Symbol`
- `Keyword`
- `List`
- `Vector`
- `Map`
- `Set`
- `Bool`
- `Nil`
- 関数値、macro 値、error 値も内部的に扱う
- channel / atom / ref ハンドルも値として扱う。詳細は並行実行の節

整数と小数の整数部に先頭のゼロがあっても、一つの十進数として読む（`012` は 12、`-01.2` は -1.2）。整数の直後にシンボル文字が続く `012猫` などは単一の Symbol として扱う。
小数リテラルは小数部の先頭のゼロを保持する（`0.001` は単一の Float）。整数部・小数部に整数型の範囲制限は適用しない。
`nil` / `true` / `false` は完全一致した場合だけリテラルとなり、`nilあ` など Unicode 文字が続く名前は単一の Symbol として扱う。

条件式では `nil`、`false`、整数 `0` を偽として扱い、それ以外は真として扱う。

比較 builtins(`>`, `<`, `=`, `>=`, `<=`, `/=`)はすべて `Bool` を返す。interpreter / JIT / AOT の全経路で同一である。 `/=` は同じ引数に対する `=` の結果を反転する。

`min` / `max` は引数が1個なら型を問わずその値をそのまま返す。引数がない場合や、2個以上の引数に数値以外の値や NaN が含まれる場合は `try` で捕捉できるエラーになる。

数値の比較と `min` / `max` は整数と浮動小数点数が混在しても整数の精度を保つ。たとえば `(> 9007199254740993 9007199254740992.0)` は `true`。同値の場合、`min` / `max` は先に現れた値をその型のまま返す。
数値の `=` は格納された数値を許容誤差なしで比較する。`1` と `1.0`、`0` と `-0.0` はそれぞれ等しく、`0` と `0.0000000000000001` は異なる。同符号の無限大同士は等しい。NaN を含む数値比較では `/=` だけが真になる。Map のキーには後述の型を区別する規則が適用される。

## 算術エラー
- `+`, `-`, `*`, `/`, `%`, `mod` は数値を受け取り、型エラーは `Arguments must be numbers` として `try` で捕捉できる
- 整数の加減乗除・剰余・単項負号は checked 演算を使い、64 ビット符号付き整数に収まらない結果は `Integer overflow`。debug / release と interpreter / JIT / AOT で共通であり、浮動小数点へ暗黙に変換しない
- `/`, `%`, `mod` のゼロ除算は `Division by zero`。浮動小数点の `0.0` / `-0.0` も含む
- `(+)` は 0、`(*)` は 1。単項 `+` / `*` も数値を検査し、単項 `-` は符号を反転する。`/` は最低2引数、`%` / `mod` はちょうど2引数
- 全引数を左から右へ一度ずつ評価した後に演算する。引数評価中の例外は以降の引数評価を中断する。エラーは `(error-value e)` で文字列を取り出せる。未捕捉時は終了コード1
- `abs` の整数結果が範囲を超える場合も `Integer overflow` として捕捉できる。`pow` の整数指数は64ビットの値と偶奇を維持する。整数同士の非負指数は `u32::MAX` までで、整数結果のオーバーフロー時は Float に変換する。

## 評価モデル
- Symbol は現在の environment から解決する。
- Keyword と数値、文字列などの self-evaluating な値はそのまま返る。
- List は最初の要素が special form なら special form として評価し、そうでなければ通常の関数呼び出しとして評価する。
- 通常の関数呼び出しでは、関数の位置にある式を一度評価し、次に引数を左から一度ずつ評価する。式が返した関数をその場で呼べる。例は `((lambda (x) (+ x 1)) 4)`。関数の評価中に例外が発生すると引数は評価しない。
- Vector と Map は中の要素を再帰的に評価する。
- Map リテラルは左から記述順に、各組のキー式、値式をこの順にそれぞれ一度だけ評価する。評価後に同じキーになる場合も各組を評価し、後の値が勝つ。途中で例外が発生したら以降の式は評価しない。完成した Map の列挙順は保証しない。
- quote や backquote で引用された Map の中の式は実行しない。
- macro expansion は評価前に走る。
- `defmacro` は registry ではなく evaluator 側で特別扱いされる。
- `gensym` は指定した接頭辞（省略時は `G__`）と連番からシンボルを作る。AOT 実行ファイルはコンパイル時のマクロ展開で発行した番号を再利用しない。

## 束縛と関数

### `defun`
- グローバル関数を定義する。
- 関数本体は最後の式の値を返す。
- 固定引数、`&rest`、自己再帰、後続定義で解決される相互再帰、`spawn` を含む関数は JIT で実行できる。固定引数の数と `&rest` の 1 枠を合わせて 8 枠を超える場合、評価器からはコンパイル済み関数のリスト引数用アダプターを通して呼び出す。
- `spawn f arg...` は呼び出し元で引数を順に一度ずつ評価し、その値を新しいタスクに渡す。未解決の関数や変数に依存する `defun` は評価器で実行し、後続の `defun` や JIT に渡せるトップレベルの `defvar` で再コンパイルを試す。
- JIT 関数と評価器は、トップレベルの `defvar` で定義した数値や変換可能な関数値などを共有する。どちらで実行した `setq` の結果も次の参照に反映される。レキシカル変数は同名のグローバル変数より優先する。
- グローバル変数に評価器専用の値を代入すると、既存の JIT 関数は評価器に切り替わる。変換可能な値に戻すと再び JIT を使える。別の関数を呼んでから更新する `(setq n (inc n))` や、変換可能な関数をベクターに保存する処理も JIT で実行できる。
- トップレベルで保存した関数値は、元の名前を別の関数に束縛しても同じ Map キーとして使える。その関数の本体が参照する名前は呼び出し時の束縛に従う。たとえば `(defun inc (x) (+ x 1))` の後で `inc` を保存すると、保存した関数は `inc` を再定義しても元の本体を使い、`+` の変更は反映する。
- 再束縛後は実行前に現在の呼び出し先を確認する。直接呼び出しのほか、関数引数、`((nth ops i) x)` や `((get ops k) x)`、`(apply (get ops k) [x])` のような間接呼び出しも、候補を検証できれば JIT で実行する。選択に使う組み込みの束縛、コレクション内の関数と捕捉値も検査する。
- 再束縛後に作る一時的な呼び出し先は関数値として公開しない。検索結果をそのまま返す場合、検証が循環する場合、対象に評価器専用の関数が含まれる場合などは、必要に応じて本体の実行前に評価器に切り替える。副作用のある本体を実行後にやり直すことはない。
- 同名のトップレベル関数を再定義すると、以前の関数値を保持したまま新しい定義を別にコンパイルできる。引数の数が変わる場合や、後続の定義を待って再試行する場合も同様に扱う。関数値が `atom` やチャネルなどに保存され、後で元の束縛を確認できなくなる可能性がある場合は、評価器の引数チェックを維持する。
- JIT と interpreter の境界では、変換できない関数値が戻り値に含まれると判定した呼び出しを interpreter で実行する。判定は本体の実行前に行い、ヘルパーに渡した引数から戻り値への伝播も調べる。

### `lambda`
- 現在の environment をキャプチャした関数値を作る。

### `defvar`
- グローバル変数を定義する。
- 既存値がある場合は上書きしない。

### `setq`
- 既存の束縛を更新する。
- `lambda` が捕捉した `let`・`let*` の束縛、関数の固定引数・`&rest` 引数、catch 節の変数を更新すると、その束縛を共有するスコープから更新後の値を参照できる。`dotimes`・`dolist`・`loop` の反復変数も同じ束縛を共有し、次の反復や `recur` による更新を参照できる。

### `let` / `let*`
- `let` は並列バインディング。各初期化式は `let` の外側のスコープで評価する。
- `let*` は逐次バインディング。各初期化式から先行する束縛を参照できる。
- `lambda` の本体にも同じスコープ規則を適用する。
- destructuring と `&rest` を使うケースは対応テストを参照する。

## 制御
- `if`: 2 分岐
- `cond`: 多分岐
- `and` / `or`: 短絡評価
- `progn` / `do`: 順次評価して最後の値を返す
- `when` / `unless`: 条件付きブロック
- `while` は条件が真の間、反復する
- `(dotimes (var count) body...)` は回数を一度だけ評価し、0 から count − 1 まで順に変数に束縛する。変数への代入はその回の残りの式から見える。次の回の値や反復回数は変わらない。正常終了時は `nil` を返す。負数や整数以外の回数は本体の実行前に `try` で捕捉できるエラーになる
- `(dolist (var coll) body...)` はコレクション式を一度だけ評価し、List または Vector の各要素を変数に束縛して本体を実行する。空の List、空の Vector、`nil` では反復せず、正常終了時は `nil` を返す。それ以外の型は本体に進む前に `dolist requires a list or vector to iterate over` として `try` で捕捉できる。コレクション式の評価中に発生した例外はそのまま伝播する。interpreter / JIT / AOT で共通
- `loop` / `recur`: スタック安全な反復。`(loop [name init ...] body...)` は束縛を持ち、body 中の任意位置の `(recur expr ...)` が全束縛を再束縛して次の反復へ進む。recur 引数の個数は束縛数と一致が必要。loop を囲まずに recur が評価器の外層へ到達した場合はエラー。interpreter / JIT / AOT の全経路で同一意味論
- `match` は stdlib のパターンマッチングマクロ。`(match expr (pattern body...)+)` では対象式を一度だけ評価する。リテラル (`=` の構造的等値)、シンボル束縛、`_` ワイルドカード、list/vector 分解 `[p0 p1]` / `[p0 p1 &rest r]`、Map 分解 `{:k p}` を組み合わせて使える。`[&rest xs]` は空の入力も含めてリストまたはベクター全体を同じ型で束縛する。Map パターンは、パターン内の全キーが存在し、各キーの値が対応するパターンと再帰的に一致したときにマッチする。各項目の検査に進んだときにキー式を一度だけ評価し、対応する値をパターンの検査と束縛に使う。`nil` もキーに格納できる値として扱い、パターンにないキーも許容する。
  節のパターンに `(pat :when guard)` を指定すると、パターンにマッチしたときにその束縛内でガードを一度評価する。真なら同じ束縛内で本体を一度評価する。偽なら節の束縛を抜けて後続の節を試す。一致する節がなければ `nil` を返す。この動作は interpreter / JIT / AOT で共通。
- `try` / `throw`: 例外系。`(try body... (catch var handler-body...))` の形で、body 中の `throw` は残りの body を中断して catch 節へ進む。catch 変数には error marker(`(error-value e)` で素の値を取出し、`(error? e)` / `(type-of e)` は `"error"`)が束縛される。catch 節なしの `try` は未捕捉エラーを外層へ伝播する。interpreter / JIT / AOT の全経路で同一意味論。コンパイル済みコードでは sentinel 伝播で実装され、関数境界・lambda 呼び出し・loop 内でも伝播する。`map`/`filter` 等の higher-order builtin のコールバック内からも例外を伝播する。spawn したタスクから別タスクの `try` への伝播は非対応

## 評価補助とメタプログラミング
- `quote` は値を評価せずに返す
- `'expr` は `quote` の糖衣構文
- 引用接頭辞（`'`、バッククォート、`,`、`,@`）と後続の式の間には空白、改行、コメントを書ける。`,` と `@` が隣接する場合は一つの接頭辞として読み、続く式を必要とする
- backquote 系は macro 展開系の処理で扱う
- マクロが受け取った Map 構文をそのまま展開結果に含めた場合、重複を含む記述順を保つ。通常の関数が自身の引用から作った Map はデータであり、後から `eval` やマクロに渡しても上書き前の式や元の記述順は復元しない。
- `macroexpand` は macro の展開結果を確認する
- `eval` は式を再評価する
- `(apply f prefix... xs)` は関数、固定の引数、末尾の列を左から一度ずつ評価する。List / Vector を展開し、`nil` は引数を追加しない。要素は再評価しない。全経路で固定長、`&rest`、対応する組み込み関数値を利用できる。例は `(apply + 1 [2 3])`。末尾の型エラーや適用先の引数個数エラーは捕捉可能
- `load` はファイルから式を読み込み順に評価する。相対 path は現在評価中のファイルのディレクトリ、または REPL/current working directory を基準に解決する
- `require` は module を一度だけ読み込む。`(require "core")` は同梱 stdlib module を読み込み、`./`、`../`、absolute path、または `.lisp` を含む文字列は file module として読み込む
- file `require` の相対 path は、呼び出し元ファイルのディレクトリを基準に解決する。AOT compile では required file の式を呼び出し元へ include したものとして扱う

## ローカルモジュール（実験機能）

```lisp
;; math.lisp
(defvar base 2)
(defun twice (x) (* x 2))
(defun add-double (x) (+ base (twice x)))
(export base add-double)
```

```lisp
;; main.lisp
(import "./math.lisp" :as math)
(print (math/add-double 20))  ; 42
(print math/base)             ; 2
```

- エントリファイル、REPL、import されたファイルのトップレベルで直接宣言する。パスはローカルファイルの文字列リテラル、別名は必須。公開名を使う式や関数定義より先に import を置く。ファイルからの相対パスは各ファイルの親ディレクトリ、REPL では現在の作業ディレクトリを基準にする。旧 `require`、`load`、同梱 stdlib とは別の機能。
- `export` はそのファイルで定義した固定引数の `defun` と、スカラーリテラル（数値、文字列、真偽値、nil、キーワード）を持つ `defvar` 定数を列挙する。例の補助関数 twice は非公開。公開名は別名で修飾し、再定義・代入はできない。既存の名前・名前空間と衝突する別名はエラー。
- 入口でも依存先でも、引数や `let` / `let*` で公開名と同名の局所変数を束縛すると、そのスコープでは局所値を参照する。入口でその変数に `setq` しても公開値は変わらない。引用した名前や局所変数の参照は、公開名の宣言前の使用には当たらない。
- モジュール内では自身の定義、明示した依存先の公開名、局所変数、コンパイル対応の組み込みを参照できる。呼び出し元の変数やマクロは探索しない。初版の式はリテラル、名前による呼出し、`quote`、単純な `let` / `let*`、`if`、`when`、`unless`、`and`、`or`、`progn` / `do`、`throw` に限定する。マクロ定義、動的な依存、再公開は未対応。
- 依存を宣言順にたどり、依存先から順に各ファイルの定義を用意して残りの初期化式を記述順に実行する。同じ環境では正規化後の同一パスを別名で参照しても初期化は一度。循環は依存チェーンを報告する。失敗したファイルの名前は公開せず再試行できる。成功済みの依存先や、初期化で発生したファイル書き込みなどの副作用は巻き戻さない。
- AOT は静的に解決した依存を同梱し、初期化はバイナリ実行時に行う。追跡できない import や未対応のモジュール式はコンパイル時にエラーになる。

## 文字列
- `(string-lines text)` は LF または CRLF で区切った行を List で返す。途中の空行と単独の CR は残し、末尾の改行に続く空要素は追加しない。空入力は空 List。
- `(string-split-whitespace text)` は連続する Unicode 空白を区切りとし、空でない部分を List で返す。空白だけなら空 List。
- `(string-split-once text separator)` は最初に一致した区切り文字列の前後を 2 要素の List で返す。不一致は `nil`。空の区切りは先頭に一致する。
- `(string-strip-prefix text prefix)` と `(string-strip-suffix text suffix)` は一致する接頭辞または接尾辞を 1 回取り除く。不一致は `nil`、全体が一致すれば空文字列。
- `substring` は文字単位で開始位置を含み、終了位置を含まない。引数の個数・型の誤りや範囲外の位置は `try` で捕捉できる
- `string-append` は引数がなければ空文字列を返す。引数に文字列以外の値があれば、引数が一つでもエラーになる
- `str` は各引数を文字列に変換し、区切りを入れず順に連結する。引数がなければ空文字列を返す
- `print` は引数を左から順に評価し、空白で区切って出力した後に改行し、`nil` を返す。引数がなければ改行のみを出力する。
- 文字列操作の引数の型エラーと `char-at` の負の添字は、インタプリタ、JIT、AOT のいずれでも try / catch で処理できる。

## コレクションと高階操作
List、Vector、Map、Set は不変。更新後の値から元の値の未変更部分を共有する。`cons`、`conj`、`assoc`、`dissoc`、`disj` を使っても既存の値は変わらない。実行経路間の値変換、表の拡張、全要素を変換する操作では全体を組み立て直す場合がある。

- `#{1 2 2}` は `(hash-set 1 2 2)` の読み取り時の略記。各式を左から評価し、重複を除く。`quote` すると展開後の呼び出し式を得る。
- `(set xs)` は List、Vector、Set、`nil` を集合に変換する。`nil` は空集合。`set?` で判定し、`(conj s x ...)` で追加、`(disj s x ...)` で削除する。等価性は Map のキーと同じで、`1` と `1.0` は別要素。
- `(set-items s)` は列挙順を保証しない Vector を返す。`(require "core")` で2集合の `union`、`intersection`、`difference` が使える。
- `(get s x default)` は Set に要素があればその値、なければ既定値を返す。
- `(get collection key [default])` は Map のキーや Vector の 0 始まりの整数インデックスを参照する。キーがなければ既定値を返す。Vector の負数、整数以外、範囲外のキーと、コレクションが `nil` または空リストの場合にも既定値を返す。既定値の省略時は `nil`。取得した要素が `nil` ならそのまま返す。空でない List など、対応外の型のコレクションには `nil` を返す
- Map のキー比較は型を区別する。List、Vector、Map は内部の値までこの規則で比較する。`=` は Map のキーを同じ規則で比較し、対応する値には通常の数値・構造比較を適用する
- `(contains? m key)` は Map のキーが存在すれば、値が `nil` でも `true` を返す。Set には要素、Vector には範囲内の整数インデックスを受け付け、その他の型には `false` を返す
- `(vals m)` は値のリストを返す。Map の列挙順は保証しない。`nil` と空 Map には空リストを返す
- `(dissoc m &rest keys)` は指定したキーを取り除いた Map を返す。第一引数が Map 以外の場合は第一引数を返す。`(merge &rest maps)` は後の Map の値を優先し、`nil` を空 Map として扱う。`(merge)` は空 Map を返す
- `(select-keys m keys)` は List または Vector に指定された存在するキーだけを残す。第一引数が `nil` の場合は `nil` を返し、キーの指定が `nil` の場合は空 Map を返す。これらの Map 操作は入力を変更せず、引数を左から右へ評価する。不正な引数は全経路で捕捉可能なエラーになる
- `(nth collection index)` は List または Vector を 0 始まりの整数インデックスで参照し、範囲外や `nil` のコレクションには `nil` を返す。負数や整数以外のインデックス、対応外のコレクション型は `try` で捕捉できる。空リストをインデックスに渡した場合はエラーメッセージに `nil` と表示する。これらの規則は interpreter / JIT / AOT で共通
- `(count xs)` は List / Vector / Set の要素数、Map のキー数、文字列の文字数（`string-length` と同じ Unicode スカラー値の数）を返す。`nil` は 0。それ以外の型は `try` で捕捉できるエラーになる
- `(zip xs ...)` は各列の同じ位置の要素を引数順にまとめた List の List を返す。List / Vector / `nil` を混在でき、最短の列で終わる。引数なし、空の列、`nil` を含む場合は空 List。型はすべての列について検査する
- `map`, `filter`, `reduce`, `some`, `every`, `find`, `for-each`, `map-indexed`, `update`, `map-keys`, `map-vals` は全経路で利用できる特殊形式。コールバックを実際に呼び出すときに引数の数を検査し、`&rest` に残りを渡す。コールバックの引数個数の不一致、数値比較の型エラー、`throw` は処理を直ちに中断し、`try` で捕捉できる
- `sort` は全要素が数値なら数値順（NaN はエラー）、他の型を含む場合は全要素の表示文字列順で安定ソートする。例は `(apply sort [[2 11 "15"]])`。
- `(sort-by key-fn xs)` は元の順に各要素のキーを一度だけ計算し、昇順に安定ソートする。キーは数値同士または文字列同士。混在や非対応のキー、NaN は捕捉可能なエラー。List / Vector の種類を保ち、`nil` には `nil` を返す
- `(map-indexed f xs)` は 0 始まりの位置と要素を順にコールバックに渡す。List / Vector の種類を保ち、`nil` には `nil` を返す
- `(map-keys f m)` と `(map-vals f m)` はキーまたは値をそれぞれ一度変換し、新しい Map を返す。`nil` には `nil` を返す。列挙順は未規定で、変換後のキーが衝突すると最後に処理した値が残る。どの値が残るかに依存しないこと
- `(update m key f args...)` は元の Map を変えず、指定キーの値を 更新関数に現在値と追加引数を渡した結果で置き換える。キーがなければ元の値は `nil`。第 1 引数が `nil` なら空 Map から始める。先頭 3 引数を左から一度ずつ評価して Map の型を検査し、成功した場合のみ追加引数を左から評価する
- 登録済みのすべての組み込み関数は、interpreter / JIT / AOT で直接呼び出せるほか、関数値としても参照できる。例は `(map abs [-1 2])`、`(reduce max 0 [3 1])`、`(apply format ["{}" 42])`、`(let ((f pow)) (f 2 10))`。マクロや特殊形式は対象外。
- `(require "core")` で以下の関数も使える。列の処理は即時評価で、List / Vector / `nil` の種類を保つ
  - `(keep f xs)` は各要素を変換し、結果が `nil` のものだけを除く。`(keep-indexed f xs)` では元の列の 0 始まりの位置も第 1 引数に渡す。どちらも `false` と 0 を残す。`(remove pred xs)` は判定が真となった要素を除く
  - `(count-while pred xs)` は先頭から判定が真の間の要素数を返す。`(take-while pred xs)` はその範囲、`(drop-while pred xs)` は残り、`(split-with pred xs)` は両方を順に並べた Vector を返す。判定は最初に偽になる要素まで各一度。`nil` に対する分割結果は `[nil nil]`
  - `(mapcat f xs)` は `map` の結果を外側の1段だけ連結し、List を返す。コールバックの戻り値は List / Vector / `nil`。空入力は空 List
  - `(reduce-kv f initial coll)` は `(f acc key value)` で集約する。Map の順序は未規定。Vector は 0 始まりの添字順。`nil` と空入力では初期値を返す
  - `(zipmap ks vs)` は `zip` と同じ規則でキーと値を組み合わせて Map を作る。同じキーには後の値を使い、対がなければ空 Map を返す
- `(require "core")` の stdlib は Clojure 風のヘルパーを提供する: `member?`, `distinct`, `frequencies`, `group-by`, `merge-with`(2 map), `get-in`, `assoc-in`, `update-in`(unary f、パスは vector), `partition`, `interleave`。`interleave` はリストとベクターを混在させても、短い方が尽きるまで交互に要素を取り出してリストにする。片方が空なら `nil` を返す。これらは Lisp 実装で、interpreter / JIT / AOT 全経路で compile される。`merge-with` は値が `nil` のキーも衝突として扱い、`get-in` はパスが存在すれば格納値をそのまま返す
- `partition` の幅は正の整数に限る。0、負数、整数以外を渡すと、空のコレクションでも `try` で捕捉できるエラーになる
- `assoc-in` と `update-in` は空でないキーパスを必要とする。空パスでは再帰や更新関数の呼び出しを行わず、`try` で捕捉できるエラーになる

### core の関数合成と条件付きの変換

`(require "core")` で次の関数とマクロを利用できる。

- `(comp f g ...)` は右端の関数に全引数を渡し、結果を一つずつ左の関数に渡す。`((comp inc abs -) 2 5)` は 4。`(comp)` は `identity`、関数が一つならその関数を返す。
- `(partial f args...)` は先頭の引数を固定し、呼び出し時の引数を後ろに追加する。固定する式の評価は作成時に一度だけ行う。
- `(complement f)` は同じ引数で関数を呼び、結果の真偽を `not` で反転する。`(juxt f ...)` は一つ以上の関数に同じ引数を左から渡し、結果を順に Vector に収める。
- `(fnil f x [y [z]])` は呼び出し時に先頭から最大3個の引数のうち `nil` の位置だけを対応する既定値で補う。`false`、0、既定値の範囲外の引数は保持する。既定値が一つなら最低1引数、二つ以上なら最低2引数を受け取り、省略された位置には追加しない。例として `(update {} :n (fnil + 0) 7)` は `{:n 7}` を返す。
- `(cond-> expr test form ...)` は初期値を一度評価し、条件を順に一度ずつ調べる。真なら直前の値を呼び出しの先頭引数に、`cond->>` なら末尾引数に渡す。偽ならその変換だけを飛ばす。途中の値が `nil` でも続ける。条件と変換は対で指定する。
- `(doto expr forms...)` は最初の式を一度だけ評価し、その値を各呼び出しの先頭引数に渡す。順に実行した後、最初の値を返す。例として `(deref (doto (atom 0) (reset! 3)))` は 3。

### core の内包表記

`(require "core")` の `(for [x xs ...] expr)` はすべての結果を即時に評価して Vector を返す。空入力では `[]` になる。`(doseq [x xs ...] body...)` は同じ順で本体を実行し、結果を集めずに `nil` を返す。

- 束縛は1組以上必要。右側の列ほど内側で反復する。各列の式は外側の束縛を参照でき、その反復ごとに一度だけ評価する。List、Vector、Set、Map、`nil` を受け付ける。Map の要素はキーと値の対。Map と Set の順序は未規定。
- 束縛先にはシンボルか `[k v]` のようなシンボルの Vector を書ける。後者は `nth` の規則で要素を取り出す。
- 各束縛の後の修飾子は記述順に適用する。`:let [name expr ...]` は逐次束縛、`:when test` は偽ならその回をスキップ、`:while test` は偽ならその段の反復を終了する。真偽の判定は通常の `if` と同じ。

```lisp
(require "core")
(for [x [1 3] y [0 1 2] :while (< y x) :let [n (+ x y)] :when (> n 1)]
  [x y n]) ; [[3 0 3] [3 1 4] [3 2 5]]
```

### core の集計と欠損値の扱い

`(require "core")` で以下の関数とマクロを利用できる。

- `(if-let (x expr) yes no)` は *expr* が真なら *x* を束縛して *yes* を、偽（`nil`, `false`, 整数 0）なら外側の環境で *no* を評価する。`(if-some [x expr] yes no)` では `nil` のときだけ *no* を選ぶ。`(when-some (x expr) body)` は `if-some` の *no* を `nil` としたもの。束縛には2要素の List または Vector を使い、初期化式は一度だけ評価する。
- `(some->> x forms...)` は `->>` と同じく直前の値を各呼び出しの末尾に渡し、`nil` に達したら残りを評価せず `nil` を返す。
- `(get-in-or m ks fallback)` は Map のキーと Vector の添字を順にたどる。空パスなら元の値、途中でパスが存在しなければ既定値、末端が存在すれば `nil` でもそのまま返す。通常の関数なので既定値の式も呼び出し前に評価する。
- `(index-by f xs)` はキー `(f x)` から要素への Map を作り、重複時は最後の要素を採用する。`(frequencies-by f xs)` はキーごとの件数を Map にする。`(distinct-by f xs)` は各キーの最初の要素を入力順に残す。いずれもキー関数を各要素に一度だけ適用する。
- `(sum xs)` と `(sum-by f xs)` は要素または変換結果を 0 から順に加算する。空の列と `nil` の合計は 0。
- `(find-index pred xs)` は最初に条件を満たした位置（0 始まり）で停止し、見つからなければ `nil` を返す。位置 0 も有効なので結果の分岐には `if-some` が使える。
- `(split-at n xs)` は `[(take n xs) (drop n xs)]` を返す。`take` と `drop` は非負整数と列（List、Vector、`nil`）を受け取り、引数の型と負の位置のエラーは `try` で捕捉できる。`(not-empty xs)` は `empty?` が真なら `nil`、それ以外は入力を返す。
- `(string-blank? s)` は `nil`、空文字列、空白のみの文字列で真。`(string-join sep xs)` は要素を `str` と同様に文字列に変換し、文字列 *sep* を間に挟む。空の列と `nil` には空文字列を返す。

## Clojure モジュール

`(require "clojure")` をファイルの先頭か REPL で一度実行する。core も読み込まれる。読み込み後に展開する式では `map`, `filter`, `reduce` にマクロを、`first`, `rest`, `cons`, `take`, `drop` に拡張した関数を使う。通常の List・Vector・`nil` を処理する2引数の `map`, `filter`, `take`, `drop` は既存の戻り値の種類を保つ。

### 遅延シーケンス

`(lazy-seq body...)` は先頭が要求されたときに本体を評価し、成功した結果を記憶する。末尾の式には List、Vector、遅延列、または終端を示す `nil` を書く。`(lazy-cons x xs)` は先頭と残りの列を連結する。`cons` も第2引数が遅延列なら同様に動く。列の中の `nil`, `false`, 整数 0 はいずれも要素として残る。

- `lazy-seq?` は遅延列かどうか、`realized?` はその列の先頭を評価済みかどうかを返す。`seq` は空なら `nil`、それ以外は先頭を持つ列を返す。`rest` は残りの先頭を要求しない。`next` は残りが空かを確認して空なら `nil` を返す。
- `(iterate f x)` は初期値、1回適用した値、2回適用した値の順で続く。`(repeat x)` は同じ値を繰り返し、`(repeatedly f)` は要素ごとに引数なしで関数を呼ぶ。後二者には先頭に非負整数の件数を指定できる。
- 遅延列に対する `map`, `filter`, `drop` は遅延列を返す。`lazy-map` と `lazy-filter` は通常の列にも遅延処理を適用する。遅延列に対する `take` は指定件数まで、`doall` は末尾まで評価して Vector を返す。無限列には必ず上限か途中終了条件を設ける。
- 遅延列と後述の途中終了値は関数を含む Map として実装する。専用の操作を使い、通常のコレクションを受け取る `count` や `for` などには先に `take` や `doall` で実体化して渡す。別タスク間での同時評価はサポートしない。

```lisp
(defun from (n) (lazy-seq (cons n (from (inc n)))))
(take 3 (from 10)) ; [10 11 12]
```

### トランスデューサー

列を省いた `(map f)`, `(filter pred)`, `(take n)`, `(drop n)` は集約関数を別の集約関数に変換する。`comp` で合成すると入力には左から順に変換が適用される。件数カウンターは適用ごとに作るため、同じ変換を繰り返し使える。

- `(transduce xf rf init xs)` は変換後の集約関数に累積値と要素を渡し、最後に累積値だけを渡して一度完了処理を行う。初期値を省くと `(rf)` を使う。`(completing rf)` は完了時に累積値をそのまま返す。第2引数に完了用の関数を指定できる。
- `(into target xf xs)` は変換した要素を `conj` で追加する。追加先は List、Vector、Set または `nil`。変換は省略可能。集約関数に直接 `conj` を使う場合は `(transduce xf (completing conj) [] xs)` のように初期値と完了処理を指定する。
- `(sequence xf xs)` は出力を要求された分だけ生成する遅延列を返す。変換や完了処理が失敗した場合、その位置を再度読むと同じ例外を送出する。状態を持つ変換の二重実行を防ぐ。
- `(reduce rf xs)` は先頭を初期値にし、空なら `(rf)` を返す。初期値を明示する3引数形も使える。`reduce` と `transduce` は集約途中で `(reduced value)` を受け取ると次の入力を要求せず、値を取り出す。`ensure-reduced` は二重の包み込みを防ぎ、`unreduced` は包まれた値を1段だけ取り出す。

```lisp
(let ((xf (comp (filter positive?) (map inc) (take 3))))
  [(into [] xf (iterate inc -1)) (transduce xf + 0 [5 0 6 7 8])]) ; [[2 3 4] 21]
```

### プロトコル

`defprotocol` は先頭引数の型でメソッドを選ぶ。各メソッドには受け手を含む固定長の引数列を1個以上宣言する。`extend-type` は1つの型に複数のプロトコルを、`extend-protocol` は1つのプロトコルに複数の型を指定できる。実装には宣言した名前と引数の数の組をすべて用意する。不一致の場合、そのプロトコルの既存実装は変わらない。

型は `protocol-type` の文字列または同名のキーワードで指定する。真偽値は `:bool`、リストは `:list`、関数は `:function`、遅延列は `:lazy-seq` に統一する。`nil` には `:nil`、未登録の型には `:default` を指定できる。`satisfies?` は既定実装を含めて呼び出し可能かを返す。

```lisp
(defprotocol Describe (describe [x]))
(extend-type :integer Describe (describe [x] (str "number " x)))
(describe 42) ; "number 42"
```

### マルチメソッド

`(defmulti name dispatch)` は全引数に選択関数を一度適用し、選んだメソッドに同じ引数を渡す。選択関数の代わりにキーワードを指定すると、引数として Map を1個だけ受け取り、そのキーの値で選択する。複数の引数を扱う場合は選択関数を指定する。`defmethod` は選択値に対応する処理を登録・置換する。`methods` は登録表、`get-method` は選択結果か `nil` を返す。`remove-method` で登録を削除できる。

`(derive child parent)` でキーワードまたはシンボルの親子関係を追加し、`underive` で解除する。循環はエラー。`isa?` は同一の値、直接または間接の親、同じ長さの Vector の要素ごとの関係を判定する。完全一致を優先し、次に最も具体的な候補を選ぶ。無関係な候補が重なるとエラーになる。`(prefer-method name x y)` は指定した候補同士で前者を優先する。候補がなければ `:default`（宣言時に `:default value` で変更可能）を使い、それもなければ呼び出し時にエラーになる。

```lisp
(defmulti render :kind)
(defmethod render :sample [event] (describe (get event :value)))
(defmethod render :default [event] "unknown")
(derive :temperature :sample)
(render {:kind :temperature :value 42}) ; "number 42"
```

プロトコル、メソッド名、マルチメソッドの宣言には未使用のグローバル名を使い、トップレベルに置く。登録と親子関係は同じ環境で共有する。モジュール内部の `*clojure-ops*`、`*multifns*`、`*hierarchy*` やマクロ展開用の関数名を再束縛すると、`eval` 内の展開や登録の参照が変わるため、これらの名前は避ける。

標準ライブラリを読み込まなくても、`(defun reader (n) (lambda () n))` のような関数が JIT から返したクロージャーを保持し、再び呼び出したり、別の JIT 関数に渡したりできる。`core` の読み込み後は `(partial + 40)` も保存して再利用できる。`(require "clojure")` の実行後は `(map inc)` などの変換も同様に扱える。遅延シーケンスの実現状態や、同じスコープで作った関数が共有する変数も保持される。

`(require "clojure")` の実行後は、トップレベルで宣言したプロトコルやマルチメソッドを JIT 関数から呼び出せる。コンパイル後の実装の置換、メソッドの登録・削除、`derive`・`underive` による親子関係の変更も次の呼び出しに反映される。AOT でも同じ順序で宣言・更新する。

宣言のマクロ展開とグローバル名の束縛は評価器が行う。標準ライブラリを使わない場合も、たとえば `(defun make (n) (lambda (x) (+ n x)))` は JIT で実行できる。返した関数は呼び出しごとに参照先を確認する。再束縛後に JIT で実行できない場合や評価器専用の引数を受け取った場合は、元の式とその関数が捕捉した値から実行環境を復元できる場合に評価器を使う。待機を伴う処理ではローカルタスクの進行も考慮する。

複数のクロージャーが `setq` で更新する変数は、JIT と評価器を行き来しても同じ保存場所を参照する。次の例では、counter を呼ぶたびに独立した変数が作られる。

```lisp
(defun counter (n)
  [(lambda (x) (setq n (+ n x))) (lambda () n)])
(defvar pair (counter 10))
(defun advance (x) ((nth pair 0) x))
(advance 3)       ; 13
(setq + -)
(advance 2)       ; 11
((nth pair 1))    ; 11
```

共有変数に評価器専用の値を入れた場合は、その値を参照するクロージャーを評価器で実行する。数値などに戻し、参照先の検査を通れば再び JIT を使える。複数の読み書きからなる更新全体の原子性は保証しない。

評価器専用の値は共有変数が GC で回収された後、後続の代入時にまとめて解放する。評価器のクロージャーが、自分を格納した変数を含む環境を保持していると、循環参照が残ることがある。長時間動作する処理では、使用後にその変数を nil に戻すと循環を解消できる。

再定義可能なユーザー関数への直接参照、評価器にしか渡せないコールバックの呼び出し、`recv` などの待機を含む場合は、クロージャーを返す関数を評価器で実行することがある。ローカルタスクの並行実行中に、コンパイル済みのクロージャーを評価器から直接呼び出す場合は、待機中も他のタスクが進めるよう実行をワーカースレッドに移す。

コンパイル可能なコールバックには、JIT 関数、対応する組み込み関数、JIT で同じスコープを扱えるラムダを使える。評価器だけが保持するローカル変数に依存する場合などは、通常の関数呼び出しでは実行前に評価器を選ぶ。元の式や実行環境を復元できないコンパイル済みクロージャーに変換できない引数を直接渡すとエラーになる。コンパイル済みのメソッドや遅延列が参照する関数を評価器専用の関数に置き換えた場合も、古い定義の実行を防ぐため、その参照を呼び出すとエラーになる。

## 並行実行

`(ref value)` はトランザクションで更新する参照を作る。`ref?` は Ref だけを判定する。`deref` は Ref と Atom のどちらも読める。`reset!` は Atom 専用。

```lisp
(require "core")
(let ((a (ref {:qty 10})) (b (ref {:qty 0})))
  (dosync ((left a) (right b))
    (setq left (update left :qty - 3))
    (setq right (update right :qty + 3))
    [(get left :qty) (get right :qty)])) ; [7 3]
```

- `(dosync ((name ref-expr) ...) body...)` では、対象の Ref を1回ずつ評価してから、同じ時点の値をローカル変数に束縛する。読み取りもこの変数を使う。最後の値を全 Ref に一括で書き込み、本体の最後の式を返す。名前や Ref の重複はエラー。
- `(swap! atom f args...)` は更新関数に現在値と追加引数を渡した結果を Atom に保存して返す。どちらも競合時には新しい値で本体や関数を再実行する。例外が外に伝われば書き込まない。取引の入れ子はエラー。I/O、別の Atom の変更、外部変数への代入やタスク生成は巻き戻せないため、本体に含めないこと。
- 低水準の `(txn-snapshot cells)` は Ref の非空ベクターまたは単一 Atom のベクターから `[versions values]` を返す。`(txn-commit! cells versions values)` は同じ順序で全バージョンを検査し、一致すれば全件更新して `true`、競合時は変更せず `false` を返す。`(transact! cells f)` は各値を引数に更新関数を呼び、戻り値 `[new-values result]` を使って確定を試みる。`txn-apply` はコールバック内の入れ子の取引を禁止する `apply`。
- REPL は入力待ち中もローカルタスクを進める。再定義した関数は次の名前解決から有効で、実行中の呼び出しや変数に保存した関数値の中身は置き換えない。

- `spawn` は別タスクで関数適用を走らせる。`(spawn f arg...)` は zero-arg thunk に lower される
- channel: `(chan)` で作る unbounded FIFO。`(send ch v)` は `nil` を含む値を配送できれば `true`、closed なら `false` を返す(例外は投げない)。`(recv ch)` は値が来るまで待ち、closed + drained なら `nil`。`(try-recv ch)` は非ブロック。`(close ch)` は冪等
- atom: `(atom v)` で作る可変参照セル。`(deref a)` で読み、`(reset! a v)` で書き換える(新しい値を返す)。同一ハンドルの `=` 比較は identity
- channel / atom は interpreter、JIT、AOT の全経路で同一の意味論を持つ。`send` が `true` を返した値は必ずいずれかの `recv` で受け取れる。待機方法のみ経路差があり、interpreted コードは最大 1ms の timeout poll + yield、compiled コードは OS thread 上で block する。評価器のローカルタスクが並行しているとき、`recv` に到達し得る JIT 関数は本体の実行前に協調実行へ切り替える。別の関数にある送信側のタスクも実行できる。このとき、関数値を取り出せる `deref` と `try-recv` も、実行前には値を確定できないため協調実行に切り替える
- channel、atom、ref、task は同一性を持つ。評価器が保持する値や実行待ちのクロージャは Rust 側の所有者が生存する間だけ GC の回収対象から外す。`(gc-root-count)` はこうした明示的なルートの個数。到達可能なオブジェクト総数やメモリ使用量は示さない。Rust 側の非走査領域に生のランタイム値を保存する場合は `dlisp_runtime::gc::Root` を保持する。
- REPL と evaluator は async ベースで動作する

### 容量付きチャネルと期限

`(chan n)` は正整数 n 件まで格納する FIFO。`send` は満杯なら空きまたは close まで待つ。`(chan-count ch)` はその時点の未受信件数。以下の ms は 0 以上の整数で、0 はその場で一度だけ試す。

| 式 | 戻り値 |
|---|---|
| `(try-send ch value)` | `:sent`、`:full`、`:closed` |
| `(send-timeout ch value ms)` | `:sent`、`:timeout`、`:closed` |
| `(recv-timeout ch ms)` | `[:value value]`、`[:closed nil]`、`[:timeout nil]` |
| `(select [a b] ms)` | `[:value index value]`、`[:closed index nil]`、`[:timeout nil nil]` |

select は空でないベクターを左から調べ、受信または終了を確認できた最初のチャネルの 0 始まりの位置を返す。閉じても残りの値を先に届ける。閉じて空になったチャネルは次の監視対象から除くこと。待機中のキャンセルは例外になる。

### 結果付きタスク

`(task f args...)` は引数を評価して非同期に呼び出す。`(task-timeout ms f args...)` は投入からの実行期限を設定する。0 なら実行枠を使わず、即座に取消済みハンドルを返す。プロセスで同時に保持できる実行枠は 256。満杯なら例外を返す。`task?` でハンドルを判定する。タスク間で渡す結果には、チャネルと同様に実行経路間で変換可能なデータを使う。ユーザー定義関数を結果として渡すことは保証しない。

- `(await t)` は完了を待って値を返す。失敗なら子の例外を再送出し、取消なら `task cancelled` を送出する。
- `(join t)` は `[:ok value]`、`[:error value]`、`[:cancelled nil]` を返す。`(join t ms)` は待機期限で `[:timeout nil]` を返し、子の実行を継続する。結果は繰り返し取得できる。
- `(cancel t)` は最初の取消要求を受理した場合に true を返す。`(task-status t)` は `:running`、`:cancelling`、`:ok`、`:error`、`:cancelled` のいずれか。
- 取消は協調的に行う。子は親の期限と取消を継承する。sleep、チャネル待機、ループ、対応する I/O などで確認する。開始済みの外部操作は巻き戻せない。計算やブロッキング処理が次の確認点に達するまで終了しないことがある。main を抜ける前に長寿命の子を取り消して join すること。
- `(require "core")` 後の `(with-task (t f args...) body...)` は本体終了時に子に cancel と join を行い、通常時は本体の結果を、例外時はその例外を返す。

### 時計とタイマー

`(unix-ms)` は Unix 時刻、`(monotonic-ms)` はプロセス内での単調時計。`(deadline-ms ms)` は 0 以上のミリ秒を単調時計に加えた期限を返す。`(remaining-ms deadline)` は負にならない残り時間。別プロセスに渡すときは残り時間に変換する。

`(require "core")` で `(sleep-until deadline)`、一度だけ遅延実行する `(after-ms ms f args...)`、各呼び出しの前に正整数 ms ミリ秒待つ `(every-ms ms f args...)` が使える。後二者はタスクを返す。定期実行は同じタスク内で逐次処理し、例外または取消で終了する。

## SQLite と永続キュー

SQLite はランタイムに同梱する。ローカルディスク上で、複数のプロセスが同じファイルを開ける。サーバー間のレプリケーションや合意形成は行わない。

- `(db-open path)` は SQLite ファイルを開き、存在しなければ作成する。文字列 `":memory:"` は接続ごとに独立した一時 DB を作る。戻り値はプロセス内でのみ有効な負の整数。上限は同時に 64 接続。外部キー制約を有効にする。
- `(db-close db)` はハンドルを直ちに無効にして true を返す。実行中の操作があれば完了時に物理接続と接続枠を解放する。閉じたハンドルの再使用は例外。同じハンドルへの操作は直列化し、取得待ちは最大 2 秒、SQLite のロック待機は 250 ms。競合が続く場合は `db: busy` を送出する。
- `(db-execute db sql params)` は結果行を返さない SQL を実行し、直接変更した行数を返す。DDL は 0。値を SQL に連結せず、プレースホルダーの順にベクターで渡す。引数は最大 999 個。引数なしの場合は `[]` を渡す。
- `(db-query db sql params)` は読み取り専用の問い合わせに対して、列名の文字列をキーとするマップのベクターを返す。行がなければ空ベクター。重複する列名には SQL で別名を付ける。
- `(db-transaction db [[sql params] ...])` は 1〜256 文を単一の書き込みトランザクションで順に実行し、各文の変更件数または結果行をベクターで返す。RETURNING を使える。エラーまたはコミット前に検知した取消で全体をロールバックする。コミットと取消が競合したときは DB の状態を確認してから再試行する。
- SQL 文字列は各 1 文、最大 65536 バイト。トランザクション制御、SAVEPOINT、PRAGMA、ATTACH、DETACH を SQL から直接指定できない。SQL 本文は信頼できるコードから与える。制約違反は `db: constraint violation`、不正な SQL は `db: SQL error` になる。
- nil は NULL、整数は INTEGER、有限の浮動小数点数は REAL、文字列は TEXT、バイトベクターは BLOB に対応する。真偽値は 1 または 0 として渡す。返却時に不正な UTF-8 や NUL を含む TEXT は例外。結果は呼び出し全体で 10000 行、65536 セル、列名を含むテキストとバイナリの合計 1 MiB まで。

`(require "db")` を読み込むと、`(with-db (db path) body...)` は本体が値を返す場合も例外を送出する場合も接続を閉じる。接続を共有する子タスクは本体の中で終了を待つ。`(db-query-one db sql params)` は 0 行なら nil、1 行ならそのマップを返し、複数行なら例外を送出する。

### ジョブの受け渡し

1. `(queue-init! db)` で専用テーブル dlisp_jobs と索引を作る。再実行できる。
2. `(enqueue! db id payload)` は空でない文字列 ID と JSON 化できるペイロードを登録する。ID と JSON 化後のペイロードは UTF-8 で合計 1048448 バイトまで。初回は true、同じ ID が存在する場合は完了済みでも false を返す。完了済み行も保持する。
3. `(queue-claim! db lease-ms)` は取得可能な最古の 1 件を確保し、`{:id "order-1" :payload ... :attempt 1 :lease-until ...}` を返す。対象がなければ nil。リースは 1〜86400000 ms、期限は Unix 時刻のミリ秒。再取得のたびに試行番号が増える。
4. `(queue-ack! db job)` は完了を記録する。`(queue-nack! db job delay-ms)` は 0〜86400000 ms 後に再取得可能にする。どちらも有効なリースの ID と試行番号が一致する場合だけ true を返す。

ワーカーの異常終了後はリースが切れると再取得できる。外部への書き込み後、完了記録の前に停止すると同じ処理を再実行し得る。外部の処理にも ID を渡して重複を防ぐ。時計の変更はリース判定に影響する。

## ノード間 RPC と運用監視

`(require "cluster")` は HTTP モジュールも読み込む。次の API は単一要求に限定した JSON-RPC 2.0 のサブセットを使う。バッチ、通知、null ID は非対応。JSON オブジェクトのキーは文字列にする。

- `(rpc-call url id method params options)` は文字列または整数の ID、文字列のメソッド名、ベクターまたはマップの引数を JSON で POST する。HTTP クライアントの期限、サイズ上限、TLS などの設定を渡せる。メソッドと本文の上書きは不可。自動再送しない。タイムアウト後も相手が処理を完了する可能性がある。
- HTTP 200 でバージョン、ID と結果・エラーの排他性を検証し、成功値をそのまま返す。リモートエラーはコードとメッセージを含むマップ、不正応答は `:invalid-rpc-response`、200 以外は `{:code :rpc-http :status n}` を投げる。通信例外は呼び出し側に伝える。
- `(rpc-dispatch methods msg)` は名前から関数へのマップを検索し、引数全体を 1 値として渡す。引数の省略時は空ベクター。予約接頭辞 rpc. と未登録名は -32601、不正要求は -32600、不正引数は -32602。ハンドラーが投げた `:invalid-service` と `:invalid-lease` は引数エラー -32602 として扱う。その他の例外は詳細を返さず内部エラー -32603 にする。HTTP では JSON 解析失敗に -32700 を返す。
- `(service-registry)` はプロセス内の登録簿を作る。`(service-register! registry name url ttl)` は空でない名前（128 バイト以内）、HTTP(S) 接頭辞付き文字列（2048 バイト以内）、有効期間（1〜86400000 ミリ秒）を受け取り、登録 ID を返す。同名・同 URL の更新で旧 ID は無効になる。最大 256 件。単調時計で期限を判定し、期限切れは次の書き込みで回収する。
- `(service-discover registry name)` は有効な URL のベクターを返す。`(service-remove! registry id)` は有効な登録を削除できた場合に真を返す。再起動で登録と ID はリセットされる。永続化、複製、合意形成、自動更新は行わない。
- `(discovery-methods registry)` で公開用マップを作れる。service.register は name、url、ttl-ms、service.discover は name、service.remove は lease を各引数マップに指定する。ID は認証情報として使えない。信頼できるノードのみに公開し、必要な操作だけを選ぶ。URL は接頭辞のみ検査するため、接続前に許可先を確認する。
- `(metrics)` はプロセス内の計測ストアを作る。`(counter-add! store name delta)` は非負整数を加算し、`(gauge-set! store name value)` は整数を設定する。更新後の値を返す。型変更不可。カウンターが符号付き 64 ビットの上限を超える場合は更新せず `:counter-overflow` を投げる。名前は空でない 128 バイト以内の文字列で最大 256 種類。登録簿と計測値は競合した更新を再試行する。
- `(log-json level event fields)` はレベル、イベント名、追加フィールドのマップと UNIX 時刻（ミリ秒）を標準エラーに JSON で 1 行出力する。
- `(cluster-handler methods live ready store)` は HTTP サーバー用の関数を返す。POST /rpc が RPC、GET /metrics が名前ごとの type と value を含む JSON。GET /live は生存、GET /ready は受け入れ可否を独立に検査する。各引数なし関数が真なら 200、偽や例外なら 503。検査関数は短時間で終了させる。その他の経路は 404。

## タスクの監視と再試行

`(require "supervisor")` で利用できる。`(supervise options f args...)` は監視タスクを返す。子の終了を待ってから同じ関数と引数で再起動する。監視タスクを取り消すと実行中の子も取り消し、終了を待つ。

| オプション | 既定値 | 動作 |
|---|---|---|
| :restart | :transient | :transient は異常終了と期限切れ、:permanent は正常終了を含む全終了、:temporary は再起動しない |
| :max-restarts | 3 | 時間枠内の再起動回数の上限。0〜1000。初回起動を含めない |
| :window-ms | 60000 | 過去の再起動を数える時間幅。1〜86400000 ms |
| :delay-ms / :max-delay-ms | 10 / 1000 | 次の起動までの待機を倍増し、上限で止める。初期値以上の上限を指定する。いずれも 0〜86400000 ms |
| :timeout-ms | nil | 子の 1 回の実行期限。指定する場合は 1〜86400000 ms |
| :name / :events | nil / nil | 文字列またはキーワードの名前と通知チャネル。通知は満杯または閉鎖時に破棄する |

通知は :event、:name、:attempt、:status、:at を持つマップ。:event は :started、:exited、:restarting、:exhausted のいずれか。:at は Unix 時刻のミリ秒。再起動上限に達した状態で再び再起動が必要になると、:code が :restart-limit、:last が最後の join 結果であるマップを送出する。再起動しない場合は子の値または例外を引き継ぎ、子の取消は :child-cancelled を送出する。

`(supervisor-start {:a [options f args...] ...})` は名前から監視タスクへのマップを返す。子はそれぞれ独立に再起動する。起動時の設定エラーでは起動済みの監視タスクも停止する。`(supervisor-status group)` は名前ごとの状態を返し、`(supervisor-stop group)` は全監視タスクを取り消して各 join 結果を返す。通常の子 1 個につき監視用と実行用に計 2 枠を使う。

`(retry options f args...)` は失敗時に必須の :retry? 関数へ例外の値を渡し、真の場合だけ再試行する。:max-attempts は初回を含め 1〜1000 回、既定 3 回。待機時間は監視と同じ :delay-ms と :max-delay-ms で設定する。最終失敗時は元の例外を送出する。書き込みの再試行には冪等性を確保する。

## スクリプト引数と入出力
- 起動時に main 関数は引数なしで呼び出される。`(defun main (&rest xs) ...)` の残余引数は `nil` になる。AOT は必須引数のある main 関数をコンパイル時に拒否する
- `(args)` は実行ファイル名を含む全プロセス引数を返す。`(script-args)` は `dlisp FILE` のファイル以降の引数を文字列のリストで返す。`FILE` 直後の区切り `--` は一つだけ消費し、以降の引数は空文字列や空白も含めて保持する。ファイル名を `dlisp -- FILE` と指定した場合、`FILE` 以降の全引数を保持する
- AOT の `(script-args)` は実行ファイル名に続く全引数を返す。REPL では空リストを返す。アプリケーション引数の不正な UTF-8 は `try` で捕捉できる
- `(string-byte-length text)` は UTF-8 のバイト数を返す。例として `"猫"` は 3 バイト。
- TCP 操作は interpreter / JIT / AOT 共通。型・引数個数・無効なハンドル・通信エラーは `try` で捕捉できる。
  - `(tcp-connect address timeout-ms)` はホスト名または IP とポートを指定して接続する。名前解決と接続試行を合わせて 1〜86400000 ミリ秒。戻り値は既存の TCP 操作で使える通信用ハンドルで、使い終えたら tcp-close する。
  - `(tcp-listen "127.0.0.1:0")` は IP アドレスとポートを指定して待ち受け、整数ハンドルを返す。IPv6 は `"[::1]:8080"` の形式。ポート 0 は OS が選ぶ。`(tcp-local-addr listener)` で実際の待受アドレスを文字列として取得する。
  - `(tls-listen address cert-file key-file)` は証明書チェーンと暗号化されていない秘密鍵を PEM ファイルから読み込み、TLS 1.2 / 1.3 で待ち受ける。第 4 引数に PEM ファイルを指定すると、そのファイルの CA を信頼し、クライアント証明書を必須とする。空の CA ストアや読み込み失敗は待受開始前にエラーになる。CA を省略するとサーバー認証のみ。失効確認と利用者ごとの認可は行わない。
  - 生の TCP 操作を使う場合は最初の I/O で TLS ハンドシェイクを行い、読み書きを接続単位で直列化する。HTTP/2 を使う場合は最初に `http-negotiate` を呼ぶ。
  - `(tcp-accept listener)` は接続を待ち、通信用の整数ハンドルを返す。ソケットの読み書きには各システムコールごとに既定で 5 秒のタイムアウトを設定する。接続全体の時間制限はない。
  - `(tcp-read-line client)` は LF または CRLF を除く 1 行を返す。空行は空文字列、EOF 直前の未終端行はその内容、EOF は `nil`。改行込みで 8192 バイトを超える行、NUL、不正な UTF-8 はエラー。読み取りエラー後は接続を閉じること。
  - `(tcp-read-bytes client length)` は 0〜65536 バイトを指定数だけ読み、0〜255 の整数ベクターを返す。0 なら空ベクター、途中で EOF に達するとエラー。行読み取りとバッファを共有する。
  - `(tcp-write-bytes client bytes)` は 0〜255 の整数だけからなるベクターを検査してから改行を加えずに全バイトを送信し、成功時は `true` を返す。
  - `(tcp-write client text)` は文字列をそのまま、`(tcp-write-line client text)` は末尾に CRLF を加えて送信し、成功時に `true` を返す。
  - ハンドルはプロセス内で共有し、待受・通信ともに `(tcp-close handle)` で明示的に解放する。成功時は `true`。待受を閉じると、接続待ちの `tcp-accept` は捕捉可能なエラーになる。開始済みの通信の読み書きは中断せず、最後の操作が終了するとソケットが閉じる。
- `(read-line)` は標準入力から 1 行読み、末尾の LF または CRLF を除いた文字列を返す。空行は空文字列、読み取る行が残っていなければ `nil` を返す
- `(read-stdin)` は同じ標準入力の残りを EOF まで、改行を保持した文字列として返す。EOF では空文字列を返す。どちらの読み取りも不正な UTF-8 や NUL を捕捉可能なエラーとして扱う
- `write-file` は指定したパスのファイルを文字列の内容で作成または上書きし、成功時に `true` を返す。コンパイラは生の NUL を含む文字列リテラルを診断する。JIT でコンパイルできない関数は interpreter で実行する
  - HTTP 要求の有無にかかわらず、保存先と同じファイルシステムで一時ファイルに書き込み、同期後に rename で一括反映する。管理下の書き込み可能なディレクトリにある通常ファイルまたは新規パスを使う。シンボリックリンク、特殊ファイル、Unix で複数のハードリンクを持つファイルは拒否する。例外として、保存先の制限を設定していない Unix の要求外では FIFO・文字デバイスに直接書き込む。
  - Unix の既存ファイルでは所有者・グループ・通常のアクセス権を引き継ぎ、新規作成は 0600（umask 適用前）。inode は変わる。拡張属性・ACL の保持は保証しない。
  - Unix の通常ファイルでは親ディレクトリの読み取り権限も必要。ファイル本体を同期後、rename し、移動元のディレクトリを同期してから一時領域を取り除き、保存先の親ディレクトリを同期して初めて `true` を返す。既に永続化された親ディレクトリを使い、ファイルシステムと記憶装置が同期要求を正しく実行する場合、成功後の電源断でも内容とファイル名が維持される。メモリ上のファイルシステム、同期を無視する装置、Unix 以外、FIFO・文字デバイスは保証の対象外。
  - 環境変数 `DLISP_TRUSTED_WRITE_DEVICES` を設定した場合、Unix の `write-file` は指定されたブロックデバイス上の通常ファイルの作成・置換に限定される。コロン区切りの絶対パスを使う。保存先の親を開いた後、そのデバイス番号といずれかのブロックデバイスの番号が一致することを一時ファイル作成前に確認する。相対パス、存在しないもの、ブロックデバイス以外は無視する。一致しない場合は `write-file error: untrusted storage` を返す。空の設定や Unix 以外での設定ではすべて拒否する。設定時は FIFO・文字デバイスへの直接出力も行わない。JSON Lines・CSV・TSV のストリーミング出力にも同じ制限を適用する。未設定時は従来どおり。これは同期を偽る装置を自動判別する仕組みではない。
  - Linux で `DLISP_TRUSTED_WRITE_REGISTRY` に実機試験の登録ファイルの絶対パスを指定すると、同じ書き込み処理で登録済みの保存先に限定する。ファイルは実効ユーザーが所有する別ファイルシステム上の非公開の通常ファイルとし、シンボリックリンクや 1 MiB を超えるものは使用できない。機体 ID が一致し、登録された UUID と装置 ID が両方とも保存先と同じブロックデバイスを指すことを一時ファイル作成前と公開直前に確認する。未登録、再試験中、期限切れ、登録更新と競合した場合、設定を読み取れない場合は `write-file error: untrusted storage` を返す。FIFO・文字デバイスへの直接出力も無効になる。両方の環境変数を設定した場合は両方の許可が必要。登録済みの周期がある場合、試験機の現在時刻が合格時刻以上、合格時刻 + 周期（1 日は 86400 秒）未満の場合だけ許可する。周期が不正な場合や合格時刻が欠けている場合は拒否する。周期のない従来の登録には時間制限がない。
  - 置換前の同期失敗なら元の内容を維持する。置換後の同期失敗は `file replaced but durability not confirmed` を含むエラーになる。新しい内容は既に公開されており、永続化の成否は不明。置換後は同期の完了を待ち、要求のキャンセルによる巻き戻しは行わない。
  - Linux で `O_TMPFILE` が使える場合、同期完了まで無名のまま書き込む。この間にプロセスが強制終了しても最後のファイル記述子を閉じると OS が回収する。Unix では公開直前、または無名ファイルを使えない環境で、保存先の親に `.dlisp-write-` と英数字 24 文字からなる専用ディレクトリを使う。この形式の名前は予約済み。すべての書き手が同じディレクトリロックを共有できる保存先を使う。ホスト間でこのロックを共有しないネットワークファイルシステムでは、他ホストが使用中の一時ファイルを回収するおそれがある。通常は処理終了時に削除する。
  - Unix では名前付き一時ファイルを作る前に書き込みごとに監視プロセスを起動する。`/bin/sh`、`/bin/rm`、`/bin/rmdir` が必要で、監視を開始できなければ公開前にエラーにする。書き手の強制終了でパイプが閉じると、監視側が直ちに回収を試みる。監視側も同時に停止した場合は、次回の起動時に回収を試みる。
  - Unix のスクリプト・REPL・テスト・AOT 実行時には、ユーザーコードの前に同じユーザーの回収記録を確認する。記録先は `XDG_STATE_HOME` と `$HOME/.local/state` の両方の「dlisp/pending-writes」（0700）。未設定・相対パスは無視する。ホーム側の記録があれば状態ディレクトリを移動しても起動時に回収できる。旧版からの移行やホームの変更時には `DLISP_RECOVERY_STATE_DIRS` に以前の状態ディレクトリの絶対パスをコロン区切りで指定すると、起動時の回収対象に加わる。参照しなくなった場所の記録はその場所を再度確認するまで残り得る。記録は保存先の親へのシンボリックリンクで、一時ディレクトリのデバイス番号・inode・予約名と、保存先の親の inode を含む。所有者・権限・識別情報を確認し、ロックを取得できた場合だけ回収する。親が見つからない場合やデバイス番号・親の inode が異なる場合は、一時的な未マウントや移動を考慮して記録を残し、次回起動時に再確認する。旧形式は、記録と一致する一時ディレクトリの存在・所有者・権限を確認できたとき、起動時に同じ記録先で親の inode を含む形式に自動移行する。利用中でも記録は移行し、ロック取得前に一時データを削除しない。旧形式で一時ディレクトリが見つからない場合は親を識別できないため記録を保持する。移行先の別の記録を上書きしない。移行できない場合も、従来のロックと識別情報の確認を経て回収を試みる。記録作成に失敗しても書き込みは続ける。保存先の移動や全記録先の変更、権限不足、電源断等で記録を利用できない場合は、同じ親への次回の書き込みでも回収を試みる。利用中のロックは待たずに飛ばす。列挙・削除に失敗した場合や Unix 以外で強制終了した場合は一時ファイルが残り得る。
- `read-file`, `write-file`, `read-line`, `read-stdin`, `file-exists?`, `is-dir?`, `is-file?`, `list-dir`, `delete-file`, `sh`, `exec` は interpreter / JIT / AOT で利用でき、型・OS エラーを `try` で捕捉できる
- 不存在の場合、`read-file` は `nil`、`file-exists?` / `is-dir?` / `is-file?` / `delete-file` は `false`。それ以外の OS エラーは例外。`list-dir` の列挙順は保証しない。`delete-file` はディレクトリを再帰削除する
- `(path-join path parts...)` は 1 個以上の文字列を実行環境のパス規則で連結する。途中で絶対パスを渡すと、それまでのパスを置き換える。ファイルにはアクセスせず、親ディレクトリ参照は解決しない。指定したディレクトリ内に収まる保証はない。`(path-absolute? path)` は絶対パスなら真。
- `path-parent` は親ディレクトリを返す。単独のファイル名なら `"."`、ルートと空入力なら `nil`。`path-name` は末尾のファイル名、`path-stem` は最後の拡張子を除いた名前、`path-extension` は先頭のドットを除く拡張子を返す。対象がなければ `nil`。例として `".env"` の拡張子は `nil`、`"a."` の拡張子は空文字列。
- `(require "core")` の `(read-lines path)` は `read-file` の結果を `string-lines` で分割する。ファイルがなければ `nil`、空ファイルは空 List。
- `exec` は `sh` の別名。ローカルタスクが並行する場合、両方とも子プロセスの終了待ち中に他のタスクを実行できるよう JIT は協調実行に切り替える。
- `sh` は単一文字列なら `sh -c`、複数文字列なら実行ファイルと引数として実行し、`{:status 整数 :stdout 文字列 :stderr 文字列}` を返す。終了コードが非ゼロでも map を返し、直接指定した実行ファイルが存在しない場合は status -1。シグナル終了も status -1
- `read-file` の内容に NUL が含まれる場合は `read-file result contains NUL`、`sh` の stdout / stderr に NUL が含まれる場合は `sh output contains NUL`。いずれも全経路で捕捉可能エラーとなり、文字列を切り捨てない
- compiled runtime の I/O は同期処理。`read-file`、`file-exists?`、`is-dir?`、`is-file?`、`list-dir`、`delete-file`、`json-parse`、`json-stringify`、`read-line`、`read-stdin`、`write-file`、`convert-records`、`tcp-accept`、`tcp-read-line`、`tcp-read-bytes`、`tcp-write-bytes`、`tcp-write`、`tcp-write-line`、`tls-listen`、`tcp-close`、`http-read-line`、`http-read-chunks`、`http-write-chunk`、`http-negotiate`、`http2-next`、`http2-reply` に到達し得る関数は、同じセッションで評価器が起動した `spawn` のタスクが並行する場合、評価器の協調実行を使う。実行経路は関数本体の評価前に選ぶ
- `read-line`、`read-stdin`、`write-file`、`convert-records`、`script-args`、上記の TCP・TLS・HTTP 組み込み、`string-byte-length`、`json-parse`、`json-stringify` の束縛をユーザー定義で置き換えると、以前コンパイルされた呼び出しも新しい束縛を使う

## HTTP クライアント

`(utf8-encode text)` は UTF-8 の整数ベクターを返す。`(utf8-decode bytes)` は 0〜255 の整数を受け取り、不正な UTF-8 と NUL は例外とする。バイナリのまま扱う場合は復号しない。

`(http-fetch url options)` は HTTP または HTTPS に発信し、`{:status 200 :headers {"content-type" "application/json"} :body [123 125]}` の形で返す。4xx と 5xx も応答として返す。応答ヘッダー名は小文字、重複は最後の値を残す。リダイレクトや環境変数によるプロキシの自動適用を行わない。接続先と TLS 設定、接続期限ごとにクライアントを共有し、キャッシュは最大 8 件。アイドル接続は各ホスト 4 本まで。

| options のキー | 意味 |
|---|---|
| `:method` | 既定は文字列 GET |
| `:headers` | 文字列同士のマップ。Content-Length と Transfer-Encoding は送信側が管理する |
| `:body` | UTF-8 文字列またはバイトベクター |
| `:timeout-ms`、`:connect-timeout-ms` | 送受信全体と接続の期限。各 1〜86400000、既定 30000 と 5000 |
| `:max-bytes` | 応答本文の上限。0 以上、既定 1048576 |
| `:ca-pem`、`:identity-pem` | HTTPS 用 PEM 文字列。指定 CA のみを信頼。クライアント認証には証明書チェーンと秘密鍵をまとめた文字列を渡す |

失敗は `http-fetch: invalid-input`、`http-fetch: timeout`、`http-fetch: connect`、`http-fetch: tls`、`http-fetch: transport`、`http-fetch: body-too-large` のように共通の接頭辞付きで識別できる。送信後の切断や期限切れでは、相手の更新が確定している可能性がある。再送の前に冪等性を確認する。

`(require "http")` 後の `(http-get url options)`、`(http-post url body options)`、`(http-post-json url value options)` は同じ形の応答を返す。最後の関数は JSON 化と Content-Type の設定を行う。`(http-read-json request-or-response)` はバッファ済みの本文を復号して解析する。JSON オブジェクトのキーは文字列にする。

## HTTP

`(require "http")` は HTTP/1.1、HTTP/2、HTTP/3 の GET と POST を扱う。HTTP/1.1 では同じ接続で最大 100 件を受信順に処理し、Connection のトークンに close があればその応答後に接続を閉じる。リクエスト間のアイドルタイムアウトや EOF では応答せず終了する。完全な HTTP 構文検証には対応しない。

- `(http-serve listener handler)` は既定で最大 4 接続を同時に処理する。待受を閉じると処理中の接続が終了してから戻る。接続受付が中断された場合や接続が確立前に破棄された場合は再試行し、その他の受付エラーでは待受を閉じて全ワーカー終了後にエラーを送出する。`(task http-serve listener handler)` または `(task http-serve-with listener handler options)` で起動したタスクを取り消すと、待受を閉じ、処理中の要求を中断してワーカーの終了を待つ。`(http-serve-one listener handler)` はワーカーを生成せず、1 接続だけを HTTP/2 でも逐次処理する。待受ハンドルは呼び出し元で管理する。
- `(http-read-request client)` の戻り値を handler に渡す。リクエスト開始前の EOF とアイドルタイムアウトでは `nil` を返す。`:method` は文字列、`:target` はクエリを含む未加工のリクエストターゲット、`:headers` は小文字の名前から文字列へのマップ、`:body` はバイトの整数ベクター。
- HTTP/1.1 では Host 必須。ヘッダーは ASCII の最大 64 行、名前は最大 128 文字。WebSocket のサブプロトコル・拡張候補を除くヘッダーの重複と GET の非空本文は 400、Expect は 417。POST は 20 桁以内の十進 Content-Length か Transfer-Encoding: chunked の一方が必要。両方を指定した場合や他の転送符号化、途中 EOF は 400、両方の欠落は 411、通常の受信で桁数超過またはデコード後 65536 バイト超は 413。構文エラー後は接続を閉じる。
- `(http-read-line client)` は CRLF を必須とし、改行込み 8192 バイトまで。`(http-read-chunks client)` は 16 進のサイズ行、データ、終端、トレーラーまで消費し、バイトベクターを返す。拡張は読み飛ばし、最大 64 行のトレーラーはヘッダーに混ぜず破棄する。本文またはサイズ行合計が 65536 バイトを超えると `nil` を返し、呼び出し側で接続を閉じる。
- `(http-chunked-response status chunks)` は文字列またはバイトベクターを要素とするベクターを受け取り、空要素を飛ばして順に送信する。文字列だけなら text/plain、それ以外は application/octet-stream。Content-Length は併用しない。`(http-write-chunk client data)` は 1 チャンクを送信し、空データなら終端を送る。
- handler は `(http-response status body)` で応答を作る。ステータスは 200、201、202、204、400、401、403、404、405、409、411、413、415、417、422、429、500、502、503、504 に対応する。`(http-write-response client response)` は文字列を UTF-8 の text/plain、バイトベクターを application/octet-stream として送る。応答開始前の handler の例外には、要求期限切れの場合は 504、それ以外は 500 を返す。

- `(http-json-response status value)` は application/json を付けた応答を作る。`(http-read-json request)` が投げる `:http-invalid-json` をハンドラーが捕捉しなければ 400 を返す。204 では本文を送らない。
- 応答マップの `:headers` は文字列同士のマップ。通常の HTTP/1.1・2・3 に適用する。`(http-format-headers headers [default-content-type])` は検査後に各行を CRLF で終える。ユーザー指定は 64 件、合計 32 KiB、1 行 8192 バイトまで。名前は ASCII トークン 1〜128 バイト、大文字小文字を区別しない重複は禁止。値は可視 ASCII と内部タブを許し、前後の空白と改行は禁止。Content-Length、Transfer-Encoding、Connection、Keep-Alive、Proxy-Connection、Upgrade、TE、Trailer、Host、Alt-Svc は指定できない。不正な応答は送信前に 500 とする。

### サーバー設定と終了処理

`(http-serve-with listener handler options)` は起動時に設定マップを検証してからワーカーを開始する。省略した項目は既定値を使う。未知のキー、型違い、範囲外の値はエラー。接続数とストリーム用ワーカー数は各 1〜224 の整数、時間は 1〜86400000 ミリ秒の整数。リクエスト期限だけは 0 も指定できる。

| キー | 既定値 | 対象 |
|---|---:|---|
| :connections | 4 | 同時に処理する接続数。超過分は受付待ちになる |
| :workers | 8 | HTTP/2・HTTP/3 で全接続が共有するストリーム用ワーカー数。HTTP/1.1 は接続タスクで処理する |
| :native-workers | プロセス上限 | 要求内の OS 呼び出しや JSON 処理などを担当する専用ワーカーの利用枠。1 からプロセス上限までの整数 |
| :stream-path | 空文字列 | POST 本文を分割受信する対象文字列。http-serve-stream の target と同じ |
| :io-timeout-ms | 5000 | TCP の各読み書き。HTTP/1.1 の次の要求待ちと WebSocket も含む |
| :handshake-timeout-ms | 5000 | TLS、QUIC、HTTP/2・HTTP/3 の接続確立の各段階 |
| :idle-timeout-ms | 10000 | HTTP/2・HTTP/3 に処理中のストリームがない時間 |
| :stream-timeout-ms | 10000 | HTTP/2・HTTP/3 のストリームごとの転送進捗がない時間 |
| :request-timeout-ms | 0 | ハンドラー開始からの経過時間。0 は無制限 |
| :shutdown-timeout-ms | 10000 | 終了要求から通信を打ち切るまでの猶予 |

- `(http-reconfigure listener options)` は稼働中の常駐サーバーに上表のキーを部分指定して変更し、true を返す。未指定の設定は維持する。検証失敗時は全項目を変更せずエラーにする。起動前、終了要求後、http-serve-one は対象外。
- 専用ワーカーは全サーバーで共有する。環境変数 `DLISP_NATIVE_WORKERS` でプロセス上限の初期値を指定する（1〜256、既定 16）。最初の設定・参照・利用時に一度だけ読み、範囲外や整数以外はエラーにする。
- `(http-native-worker-limit)` は現在のプロセス上限を返す。`(http-set-native-worker-limit n)` は 1〜256 の整数を受け取り全サーバーの合計上限を変更し、true を返す。不正な値なら変更せずにエラーにする。`:native-workers` は待ち受けごとの設定で、明示した値はプロセス上限を変更しても保持する。実効上限は両方の小さい方で、未指定ならプロセス上限に追従する。上限を下げても実行中の処理を止めず、空きができるまで新規処理を待たせる。
- 接続とストリームは新しい上限まで受け付ける。引き下げ時は既存の処理を継続し、空きができるまで新しい処理を待たせる。タスクは必要時に生成し、上限変更後も終了まで再利用する。コンパイル実行時には待機中のタスクもスレッドを使うため、複数サーバーや他の spawn と併用する場合はプロセス全体の余裕を確保する。
- 期限の変更は各タイマーを次に開始・更新するときから適用する。TCP の I/O 期限は接続受付時と HTTP/1.1 の要求行を読み始めるときに設定する。待機中の読み取りや既存 WebSocket には遡及しない。ストリーミング対象は HTTP/1.1 の POST ヘッダー受信時、HTTP/2・HTTP/3 のストリーム受付時に決める。
- `(http-shutdown listener)` は待受ハンドルを消費し、終了を要求して true を返す。ハンドラー内からも呼べる。HTTP/1.1 は次の要求待ちを解除し、進行中の応答を送ったら接続を閉じる。HTTP/2・HTTP/3 は GOAWAY を送り、新しいストリームを処理しない。受け付け済みの処理と WebSocket には猶予を与える。通常のタイムアウトも引き続き有効。
- 要求ごとにハンドラーの呼び出し時点の `:request-timeout-ms` を使う。`(http-request-timeout request ms)` でその要求だけ 0〜86400000 ミリ秒に変更できる。起点はハンドラー開始時点のまま。期限切れ後の延長はエラー。通常の本文受信や処理枠の待機は含まない。応答生成前に期限が切れた場合はハンドラー復帰時に 504 を返す。送信開始後は新しいステータスを送らない。
- `(http-serve-one listener handler)` を含め、要求マップの内部用 `:cancel-token` はハンドラー、応答コールバックとその子タスクが終了するまで有効。終了猶予切れ、切断の検知、リクエスト期限切れで `(http-cancelled? request)` は true になり、`(http-check-cancelled request)` は "HTTP handler cancelled" を throw する。`(http-cancellable-sleep request ms)` は 0〜86400000 ミリ秒待機できる。
- ハンドラーとその応答コールバックの `sleep`、`recv`、`(http-cancellable-sleep request ms)` は待機中に約 10 ミリ秒以下の間隔で確認し、キャンセル時に同じ例外を送出する。サーバーは全ワーカーの復帰を待つ。
- 要求内の `spawn` はその時点の要求を子孫タスクに継承する。起動後に変更した期限も共有する。応答終了時（正常終了を含む）にも残った子孫をキャンセルし、実行開始前にキャンセルされた子の本体は実行しない。引数は従来どおり呼び出し元で評価する。子の終了は親や兄弟をキャンセルしない。親は子の完了を待たず、子の例外は親に伝播しない。要求外の `spawn` は独立して動く。
- 計算ループ（`loop` / `recur`、`while`、`dotimes`、`dolist`）では 256 回の反復を目安にキャンセルを確認し、同じ例外を送出する。ネイティブ処理も次の区切りで確認する。
  - `apply` の引数展開、`sort-by` のキー計算、`map`、`map-indexed`、`filter`、`reduce`、`some`、`every`、`find`、`for-each`、`map-keys`、`map-vals`、`append`、`reverse`、`flatten`、`zip`、JSON の値変換、`path-join`、`string-split`、`string-replace`、`list-dir` の走査は約 256 ステップごと。コンパイル時はリストの `count`、`nth`、`last`、`butlast`、`take`、`drop` などの内部走査も対象。
  - `string-lines` と `string-split-whitespace` は入力を 256 文字走査するごとに確認する。長い 1 行、単語、空白の連続でも区切りを待たずに確認する。
  - 要求内のファイル読み取り、属性取得、ディレクトリ列挙、TLS 設定読み込み、JSON 解析・シリアライズ、ファイル書き込みの準備は専用ワーカーで実行する。処理枠や結果の待機も約 10 ミリ秒ごとにキャンセルを確認する。中断できない OS 呼び出しやライブラリ処理からは復帰を待たずに離れ、結果を破棄する。呼び出し自体は復帰まで枠を使う。任意の FFI、巨大な値の単一コピー、削除開始後の `delete-file` は強制停止しない。
  - Unix の `read-line`、`read-stdin` と FIFO 読み取りは入力待ちも中断する。標準入力の読みかけのバイト列は次の読み取りで利用できる。
  - 要求内の `write-file` は準備中に 64 KiB ごと、同期後、呼び出し元での rename 直前にキャンセルを確認する。反映前にキャンセルを検出すると既存ファイルは変わらず、新規ファイルも作成しない。最終確認後の rename や反映済みの変更は取り消さない。
  - `sh` は標準出力・標準エラーの取得と終了待ちを中断し、子プロセスを終了して回収する。要求内では標準入力を閉じる。Unix では専用プロセスグループ全体に終了シグナルを送る。別グループに移ったプロセスは対象外。
- ハンドラーと応答コールバックの TCP・TLS の読み書き、HTTP/2・HTTP/3 のストリーム入出力待ち、WebSocket の読み書きもキャンセルを確認する。通信固有の期限は引き続き有効。要求期限を過ぎて本文の分割受信を中断した場合、応答開始前なら 504 を返す。HTTP/1.1 では未読の本文が残る接続を再利用しない。
- Linux の HTTP/1.1 では TCP の受信終了も待機時のキャンセル対象になる。送信側だけを閉じて即時応答を読むことはできるが、待機を伴う処理では接続を維持すること。他の Unix では未読データの後で EOF を検知し、非 Unix ではソケットエラーを確認する。HTTP/2・HTTP/3 はストリーム処理の終了を検知する。HTTP/2 のリセットはそのストリームだけが対象。HTTP/3 では QUIC の STOP_SENDING を応答書き込みと独立して監視する。受信時に対象ストリームの通信処理を終了し、実行中のハンドラーは次のキャンセル確認時に中断する。
- Unix では `(http-shutdown listener "signals")` で SIGINT・SIGTERM による終了を登録できる。Tokio のシグナル処理はプロセス全体に作用し、受付終了後も OS の既定動作に戻らない。専用プロセスでのみ登録する。Unix 以外ではこの登録呼び出しは nil を返し、待ち受けを継続する。
- 低水準の `(http-timeouts listener io handshake idle stream grace)` は上表の 5 種類の期限を一度だけ設定する。常駐サーバーでは代わりに内部の `http-settings` で設定し、`http-pool` で処理枠を管理し、`http-cancel` で要求ごとのキャンセルを管理する。`(http-read-line client "request")` は HTTP/1.1 要求行の待機を終了時に解除する。`(http-draining client)` は接続元のサーバーが終了処理中なら true、それ以外なら nil を返す。

### HTTP/2

- `(http-serve-one listener handler)` は最初に `(http-negotiate client)` を呼ぶ。TLS の ALPN で h2 を優先し、HTTP/1.1 または ALPN なしなら `http/1.1` を選ぶ。平文は HTTP/1.1 のみ。TLS ハンドシェイクの期限は既定で 5 秒。
- HTTP/2 は接続ごとに同時 16 ストリーム、合計 100 件まで。既定では常駐サーバー全体でストリーム用の Lisp ワーカー 8 個を共有し、同じ接続のハンドラーも並列に実行する。応答順序はリクエスト順に依存しない。ストリームの入出力処理には既定で 10 秒の期限があり、分割受信のデータをワーカーへ渡したときと DATA 送信が進んだときに更新する。処理中のストリームがない状態が既定で 10 秒続くと接続を閉じる。ストリーム終了時には対応するハンドラーにキャンセルを通知する。
- `(http2-next client)` は `[method target headers body]`、接続終了時は `nil` を返す。標準ライブラリは HTTP/1.1 と同じキーを持つリクエストマップを作る。`:authority` は `"host"` に対応する。ヘッダーリストの上限は 32768 バイト、通常のヘッダーは最大 64 行。複数の Cookie は受信順にセミコロンと空白で連結する。POST は Content-Length なしでも受信し、通常の本文は最大 65536 バイト。
- `(http2-reply client status parts)` は直前に受け取ったストリームに応答する。第 3 引数は文字列やバイトベクターを並べたベクター。`(http-chunked-response status chunks)` の各要素も連結して DATA フレームで送る。Connection と Transfer-Encoding は送らない。
- `(http2-next client "stream")` はストリーム専用ハンドルを返す。これを引数に `(http2-next stream)` で一度だけリクエストを取得し、`(http2-reply stream status parts)` で応答したら `(tcp-close stream)` で解放する。キャンセル済みならリクエストは nil。標準ライブラリがこの手順を管理する。

### HTTP/3

- `(http3-listen address cert-file key-file)` は IP アドレスとポートを指定して UDP で待ち受ける。QUIC と TLS 1.3 を使い、ALPN は h3。PEM と任意の第 4 引数のクライアント CA は tls-listen と同じ形式。TCP の待ち受けと Alt-Svc の広告は行わない。
- `(http-serve listener handler)` と `(http-serve-stream listener target handler)` で HTTPS の GET と POST を扱う。HTTP/2 と同じ要求マップ、ストリーム専用ハンドル、本文上限、並列ワーカーを使う。接続ごとに同時 16 ストリームまで。既定で 10 秒間転送が進まない応答はリセットする。WebSocket の拡張 CONNECT も受け付ける。
- `(https-listen address cert-file key-file)` は TCP と UDP を同じ IP アドレス・ポートで待ち受ける。ポート 0 の場合は TCP が取得した番号を UDP でも使用する。一方の確保に失敗した場合は両方を解放してエラーにする。証明書・秘密鍵・任意の第 4 引数のクライアント CA は共通。待ち受けハンドルを閉じると両方の受付が停止する。常駐時は既定で接続枠 4 個とストリーム用ワーカー 8 個は共有する。
- 同時待ち受けの HTTP/1.1・HTTP/2 応答には Alt-Svc で同じホストの h3 と実際の UDP ポートを広告する。例えばポート 8443 の値は h3=":8443"。`(http-alt-svc client)` は受け付けた TCP 側の TLS 接続でこの値を返す。単独待ち受け、QUIC 接続、待ち受け終了後は nil。

### 本文のストリーミング

- `(http-serve-stream listener target handler)` はクエリ込みの target に完全一致する POST だけをストリーミングで扱う。ハンドラーは `:body` の代わりに `:body-stream` を受け取り、`(http-body-next stream)` を繰り返して最大 16384 バイトずつ整数ベクターで読む。正常終了は nil、途中切断や不正な形式はエラー。ハンドルはハンドラーとその応答生成コールバック内だけで使い、解放はサーバーに任せる。本文は最大 1 GiB。HTTP/1.1 のサイズ行合計にも同じ上限を適用する。
- HTTP/1.1 の `(http-body-open client framing)` は長さの整数または文字列 "chunked" を受け取る。`(http-body-next stream "status")` は読了時 200、未読ありなら 0、読み取り失敗なら 400。未読部分が残る接続は再利用しない。
- HTTP/2 では `(http-negotiate client target)` で対象を指定し、専用ハンドルで受信する。ストリーミング時はリクエストベクターの本文欄が nil になり、ストリーム専用ハンドルから直接読める。通常の応答本文はメモリ上で組み立てる。
- `(http-stream-response status producer)` を返すと、ヘッダー送信後に producer が出力ハンドルを受け取る。`(http-stream-write output data)` は UTF-8 文字列またはバイトベクターを application/octet-stream として順次送信する。空要素は無視する。HTTP/1.1 は chunked、HTTP/2 はフロー制御付きの DATA を使い、小さい書き込みはまとめることがある。送信先が遅い場合は書き込みが待機する。
- HTTP/1.1 では標準ライブラリが専用の出力ハンドルを `(http-stream-open client)` で作成する。producer が正常に戻ると標準ライブラリが `(http-stream-write output)` で終端を送る。終端の再送は無視し、終端後のデータは拒否する。例外時は HTTP/1.1 の接続を閉じるか HTTP/2 の該当ストリームを中断する。出力ハンドルはコールバック内でのみ使う。HTTP/1.1 で応答開始時に未読の本文があるときは応答後に接続を閉じる。

### WebSocket

- `(websocket-select request protocols)` はサーバーの候補ベクターの順で、大文字小文字を区別してクライアントの提示と照合する。一致しなければ nil。`(websocket-protocol response selected)` は選んだ名前を応答に設定し、nil なら応答をそのまま返す。必須の場合はハンドラーで不一致を拒否する。Sec-WebSocket-Protocol と Sec-WebSocket-Extensions の複数行はカンマ区切りで結合する。
- `(websocket-deflate response)` は通常・分割の両モードで permessage-deflate の交渉を有効にする。送信窓は 15 ビット固定で双方ともメッセージごとに圧縮履歴を破棄する。引用符付きの拡張一覧や対応できない提案では圧縮しない。受信上限は展開後にも適用する。機密情報と外部入力が混在するメッセージでは圧縮を避ける。
- 低水準の `(websocket-open client key mode selected offered extensions)` はモード "messages" または "parts"、選択名、候補一覧、拡張一覧を受け取る。未選択や圧縮無効の場合は対応する引数を空文字列にする。提示されていない名前は選択できない。
- HTTP/1.1 GET のハンドラーから `(websocket-response callback)` を返すと、サーバーは Upgrade、Connection、バージョン 13 とキーを検証し、101 応答後に callback を WebSocket ハンドル付きで呼ぶ。無効な要求には 400 を返す。Origin の許可判定や認可はハンドラー側で行う。
- `(websocket-open client key)` が接続を切り替える。`(websocket-read ws)` は文字列またはバイトベクターを返し、Close なら nil。`(websocket-write ws data)` は同じ型を送る。Ping に自動応答し、分割フレームは再構成する。通常モードのメッセージは最大 1 MiB。NUL を含むデータにはバイナリを使う。読み書きは逐次処理で HTTP/1.1 では TCP の既定 5 秒のタイムアウトが適用される。callback 終了時に接続を閉じる。TLS とクライアント証明書認証も利用できる。
- HTTP/2 は RFC 8441、HTTP/3 は RFC 9220 の拡張 CONNECT を有効にする。HTTP/3 で認識できる未対応の拡張プロトコルには 501 を返す。メソッドは CONNECT、プロトコルは websocket、スキームは https、バージョンは 13。ハンドラーには `:method` が "CONNECT" の要求を渡す。許可時は 200 を返し、該当ストリームの DATA で WebSocket フレームを転送する。HTTP/1.1 用のキーは使わない。専用ハンドルを使わない従来の `(http2-next client)` は拡張 CONNECT だけに 400 を返し、次の要求を待つ。接続中はストリーム用ワーカーを 1 個使用する。
- `(websocket-stream-response callback)` は分割モードを選ぶ。`(websocket-read-part ws)` は `[kind bytes boundary]` を返す。種別は "text" または "binary"、本文は最大 16384 バイトの整数ベクター、境界は "more" または "final"。Close は nil。単一フレームも分割し、1 メッセージの上限は 1 GiB。UTF-8 の文字境界をまたぐことがある。テキストは逐次検証するので、最後まで正常に受信したことは "final" で確認する。
- `(websocket-write-part ws kind bytes boundary)` も同じ形式で、最終部分まで同じ種別を指定する。通常モードと分割モードは混在できない。低水準の `(websocket-open client key "parts")` は分割モード用で、HTTP/2 と HTTP/3 では専用ハンドルと空文字列を渡す。

## JSON

- `(json-parse text)` は JSON 文書を読み取る。`(json-stringify value)` は対応する値を余分な空白のない JSON 文字列に変換する。いずれも引数は一つで、interpreter / JIT / AOT で利用できる
- JSON の null は `nil`、真偽値は Bool、文字列は String、配列は Vector、オブジェクトは String キーを持つ Map に対応する。オブジェクトに同じキーが複数ある場合は最後の値を使う
- 小数点や指数表記のある数値は有限の Float、それ以外の数値は符号付き 64 ビット整数として読み取る。範囲外の整数、無限大、NaN はエラーとなる
- 配列とオブジェクトの入れ子は合計 128 層まで。String 以外の Map キー、List などの対応外の値、不正な JSON は `try` で捕捉できる
- JSON 入力の文字列やキーにある `\u0000` と、変換時に検出された NUL は `try` で捕捉できる。DLisp ソースの文字列リテラルに生の NUL を直接含めると、AOT ではコンパイル時にエラーになる
- `json-parse` と `json-stringify` も、ユーザー定義が組み込みの束縛より優先される
- `json-parse` と `json-stringify` は名前で参照し、`map` などの高階関数に渡せる

### JSON Lines
- `(require "core")` の `(json-lines-parse text)` は LF / CRLF 区切りの各行を `json-parse` で読み、Vector を返す。末尾の改行は省略可能。空入力は空 Vector。空行は不正な行として扱い、JSON の null は要素 `nil` として残す。
- `(json-lines-stringify xs)` は List / Vector の各要素を `json-stringify` で変換し、各行の末尾に LF を付ける。空の列と `nil` は空文字列になる。読み書きの変換エラーには 1 始まりの行番号が付く。
- `(read-json-lines path)` はファイルを一括で読み、存在しなければ `nil` を返す。`(write-json-lines path xs)` は全行の変換に成功してから `write-file` に渡し、書き込みに成功すると `true` を返す。どちらもファイル全体をメモリ上で扱う。

### JSON Lines のストリーミング

次の高階操作は `require` なしで interpreter / JIT / AOT から呼び出せる。引数は左から右に 1 回ずつ評価し、コールバックは入力順に 1 件ずつ実行する。これらは特殊形式なので、関数値が必要な場所ではラムダで包む。同じ名前のユーザー関数がある場合も、呼び出しの先頭では特殊形式が優先され、関数値の位置ではユーザー関数を参照する。

全行の配列は作らない。必要なメモリは入出力バッファ、最大レコードのサイズ、集計値、コールバックが保持するデータに依存する。

- `(reduce-json-lines f init path)` は各行で `(f acc row)` を呼び、最後の集計値を返す。空ファイルでは初期値を返す。集計値がクロージャを含む可能性がある場合、JIT と評価器の境界では副作用の開始前に評価器を選ぶ。
- `(map-json-lines f input output)` は各行の `(f row)` を 1 件ずつ書く。戻り値が `nil` の場合も JSON の null を書く。
- `(filter-json-lines pred input output)` は `(pred row)` が真のレコードだけを JSON に変換し直して書く。空白やキーの順序は保持しない。
- `(generate-json-lines f count output)` は 0 から指定件数未満の各整数について `(f i)` の結果を書く。件数は非負整数。

読み取りは UTF-8 の LF / CRLF 区切りで、末尾の改行は省略できる。入力ファイルの不存在、空行、不正な JSON は例外になる。変換規則は `json-parse` と `json-stringify` と同じ。変換エラーには 1 始まりの入力行番号が付き、生成では出力行番号になる。コールバックが投げた値はそのまま伝播し、以降の行は処理しない。すでに行ったコールバックの副作用は残る。

書き込みを行う 3 形式は出力件数を返し、各レコードの末尾に LF を付ける。0 件なら空ファイルを作る。保存先は通常ファイル用のパスに限り、一時ファイルのため出力サイズ相当のディスク空き容量が必要。入力と同じパスも指定できる。全行の処理後に `write-file` と同じ方式で置き換える。置換前の失敗やキャンセルでは既存の保存先を変更しない。置換後の同期エラーの扱いも `write-file` と同じ。ローカルタスクが並行する場合は、同期 I/O が他のタスクを止めないように評価器の協調実行を使う。

```lisp
(generate-json-lines (lambda (i) i) 100000 "numbers.jsonl")
(filter-json-lines (lambda (n) (= (mod n 2) 0)) "numbers.jsonl" "even.jsonl")
(map-json-lines (lambda (n) (* n 2)) "even.jsonl" "double.jsonl")
(reduce-json-lines + 0 "double.jsonl")
```

### CSV と TSV のストリーミング

次の特殊形式は `require` なしで interpreter / JIT / AOT から呼び出せる。形式は関数名で選ぶ。ファイル名の拡張子は問わない。

| CSV | TSV | 処理と戻り値 |
|---|---|---|
| `(reduce-csv f init path)` | `(reduce-tsv f init path)` | 入力順に `(f acc row)` を呼び、最終値を返す。空ファイルなら初期値を返す。 |
| `(map-csv f input output)` | `(map-tsv f input output)` | 各レコードの `(f row)` を書き、出力件数を返す。 |
| `(filter-csv pred input output)` | `(filter-tsv pred input output)` | `(pred row)` が真のレコードを同じ形式で書き直し、出力件数を返す。 |
| `(generate-csv f count output)` | `(generate-tsv f count output)` | 0 から指定件数未満までの整数について `(f i)` を書き、出力件数を返す。件数は非負整数。 |

入力は UTF-8 で、先頭の BOM は 1 個読み飛ばす。改行は LF または CRLF。最終レコードの改行は省略できる。ヘッダーも含め、各レコードを文字列のベクターで渡す。先頭のゼロ、空白、末尾の空セルを保持する。列数は可変で、空行は `[""]` になる。

- CSV はカンマ区切り。二重引用符で囲んだセルではカンマや改行をデータとして扱い、連続した二重引用符 2 個を 1 個に戻す。引用符の閉じ忘れや不正な位置の引用符はエラーになる。
- TSV はタブ区切り。引用符とバックスラッシュは通常の文字として扱う。出力セルにタブ、CR、LF が含まれるとエラーになる。

変換・生成では空でないベクターを返す。各セルには文字列、有限の数値、真偽値、`nil`（空セル）を使える。NUL は扱えない。出力は各レコードの末尾に LF を付け、CSV の引用符は必要に応じて付け直す。出力件数が 0 なら空ファイルになる。

入力が存在しない場合や変換に失敗した場合は例外になる。変換エラーには 1 始まりの入力レコード番号が付く。引用符内の改行は数えず、生成時は出力レコード番号を使う。コールバックが投げた値はそのまま伝播する。

[JSON Lines](#json-lines-のストリーミング) と同じく、全件の処理後に通常ファイルを置き換える。入力と同じパスも指定できる。置換前の失敗やキャンセルでは既存のファイルを保持する。コールバック自身の副作用は残る。出力相当の一時ディスク容量が必要で、メモリ使用量は最大レコード、集計値、コールバックが保持するデータに依存する。ローカルタスクが並行する場合や集計値にクロージャが含まれ得る場合の JIT の扱いも JSON Lines と同じ。

```lisp
(generate-csv (lambda (i) [i "item"]) 100000 "rows.csv")
(filter-csv (lambda (row) (= (mod (string->number (nth row 0)) 2) 0))
            "rows.csv" "even.csv")
(reduce-csv (lambda (n row) (+ n 1)) 0 "even.csv")
(map-tsv (lambda (row) [(nth row 0)]) "rows.tsv" "ids.tsv")
```

### レコードのストリーミング変換

`(convert-records from to input output [:header] [:filter predicate] [:cast column type]... [:transform column f]... [:compute name-or-append f]... [:columns selectors] [:rename names])` は 2 つの異なる形式を指定し、入力パスから出力パスへ 1 レコードずつ変換する。形式は `:csv`、`:tsv`、`:json-lines`（別名 `:jsonl`）。コロンを除いた同名の文字列も使える。パスは文字列で、拡張子は問わない。戻り値は出力したデータの件数。組み込み関数なので `require` は不要で、関数値としても渡せる。

- オプションなしでは、ヘッダーもデータの 1 件として数える。CSV と TSV は各セルの文字列と列順を保持する。JSON Lines との変換では 1 レコードが 1 個の空でない JSON 配列に対応する。行ごとに列数が異なってもよい。
- 表から JSON Lines へ `:header` を指定すると、先頭レコードをキー名として消費し、各データ行を JSON オブジェクトにする。列数の不一致はエラー。ヘッダーだけの表なら空ファイルを出力する。
- JSON Lines から表へ `:header` を指定すると、先頭オブジェクトのキーを出現順にヘッダーとして書く。以後のオブジェクトは同じ列順に並べる。キーの不足・追加、空オブジェクトはエラー。どちらの方向も列名は空でない一意な文字列とし、ヘッダーは件数に含めない。CSV と TSV の間でも `:header` を指定でき、先頭行を列名として読み書きする。
- 既定では表のセルはすべて JSON 文字列になる。逆方向では数値・真偽値を元の字面のまま書き、null は空セルにする。JSON の文字列はエスケープを復元する。型や null と空文字列の区別は表への変換で失われる。入れ子の配列・オブジェクト、NUL、TSV で表現できないタブや改行はエラー。
- [CSV と TSV](#csv-と-tsv-のストリーミング) の引用符・改行・BOM の規則を使う。JSON Lines は UTF-8 で 1 行 1 レコード。空行はエラー。空ファイルはどの方向でも 0 件で、空の出力ファイルを作る。データの変換エラーには 1 始まりの入力レコード番号が付く。
- 変換自身のメモリ使用量は最大レコードと列定義、入出力バッファに依存する。出力には通常ファイルを使い、出力相当の一時ディスク容量が必要。`write-file` と同じ保存先制限・置換処理を使い、同じパスへの変換でも置換前のエラーやキャンセルでは元ファイルを保つ。

入力形式と列数の検証後、オプションの記述位置によらず、行の絞り込み → 型変換 → セルの加工 → 計算列の追加 → 列の選択・並べ替え → 改名の順に処理する。`:cast`、`:transform`、`:compute` は繰り返し指定でき、各段階の中では記述順に実行する。ほかのオプションは各 1 回まで。

- `:filter` は各データ行を 1 引数で受け取り、DLisp で真となる行だけを残す。引数は選択・改名前の全列を含み、`:header` 付きなら元の列名をキーとするマップ、なしならベクター。どの形式でも値は文字列で、JSON の数値と真偽値は元の表記、null は空文字列になる。関数からの例外はそのまま伝播し、出力を置き換えない。
- `:cast column type` は入力列を指定した型に変換する。列は 0 始まりの番号、または `:header` 付きなら元の名前でも指定できる。同じ列の型指定は 1 回まで。`:string` は元の文字列を保つ。`:integer`（`:int`）は符号付き 64 ビットの十進整数、`:float` は有限の倍精度浮動小数点数、`:boolean`（`:bool`）は `true`・`1` または `false`・`0` に対応する。前後の空白は取り除かない。空文字列を含め、指定の型として読めないセルはエラー。除外した行の型変換は行わない。
- `:transform column f` は入力列の現在のセル値を 1 引数で渡し、戻り値で置き換える。列の指定方法は `:cast` と同じ。同じ列に複数回適用できる。
- `:compute name f` はその時点の全列を含む行を 1 引数で渡し、戻り値を末尾に追加する。`:header` 付きなら行はマップで、列名は既存の列や先に追加した列と重複しない空でない文字列を使う。ヘッダーなしなら `:compute :append f` と書き、行はベクターになる。追加した列は次の計算から参照できる。
- 加工と計算の戻り値は文字列、整数、有限の浮動小数点数、真偽値、`nil` に限る。JSON Lines には各型を保って書き、`nil` は JSON の null にする。CSV・TSV では数値と真偽値は文字列、`nil` は空セルになる。型変換や戻り値のエラーには入力レコード番号と列名または列番号が付く。関数による例外はそのまま伝播し、出力を置き換えない。
- `:columns` は空でないベクター。計算列を含む 0 始まりの列番号を出力順に指定する。`:header` 付きなら元の列名や計算列名も使え、番号と混在できる。同じ列の重複や存在しない列はエラー。JSON オブジェクトの列番号は先頭オブジェクトのキー順で決まる。
- `:rename` は計算列を含む改名前の列名から出力名への文字列マップで、`:header` が必要。選択した列だけを対象に一括で置き換え、指定のない名前は維持する。選択外の列、空の名前、出力名の重複はエラー。
- ヘッダー自体は判定しない。全データ行を除外した場合も、列名を読み取れたなら CSV・TSV の出力にはヘッダーを残す。JSON Lines にはヘッダー行を書かない。

```lisp
(convert-records :csv :json-lines "rows.csv" "rows.jsonl" :header)
(convert-records :json-lines :tsv "rows.jsonl" "rows.tsv" :header)
(convert-records :tsv :csv "rows.tsv" "copy.csv")

;; active 列で絞り込み、name と id をこの順に残し、id の出力名を変更する
(convert-records :csv :jsonl "users.csv" "active.jsonl" :header
  :filter (lambda (row) (= (get row "active") "yes"))
  :columns ["name" "id"] :rename {"id" "user_id"})

;; qty と price を数値にしてから乗算する。JSON の total は数値になる
(convert-records :csv :jsonl "orders.csv" "totals.jsonl" :header
  :cast "qty" :integer :cast "price" :float
  :transform "item" string-trim
  :compute "total" (lambda (r) (* (get r "qty") (get r "price")))
  :columns ["item" "total"])

;; 2 列の TSV から、個数を 2 倍した計算列を末尾に追加する
(convert-records :tsv :csv "items.tsv" "items.csv"
  :cast 1 :int :compute :append (lambda (r) (* 2 (nth r 1))))

;; ヘッダーなしの TSV から第 3 列、第 1 列の順で取り出す
(convert-records :tsv :csv "raw.tsv" "selected.csv" :columns [2 0])
```

## JIT / AOT
- `defun` された関数は interpreter path と JIT path の両方を持ち得る
- JIT 実行では boxed runtime value ABI を使って interpreter の `Value` と相互変換する
- `dlisp compile` は Cranelift backend を使って object を作り、`cc` で `runtime` と link する。出力先が入口ファイルや、コンパイル中に `import` / `require` / `load` で読み込んだソースと同一ならリンク前にエラーにする。間接的な依存先やマクロ展開中の読み込みも含む
- JIT 境界で throw が pending の場合、interpreter は body を再実行せず catchable error として扱う
- `dlisp --explain-jit FILE` はスクリプトが完了するときや組み込みの `exit` を呼んだときに、定義の最終コンパイル結果を関数名順で標準エラー出力に表示する。評価エラーで終了するときは、その時点までの結果をエラーに続けて表示する。再試行での成功、未解決または非対応の呼び出しや値、未コンパイルの依存先、コンパイル失敗を区別する
- 組み込みの `exit` による診断出力の待ち時間は最大 50 ms。標準エラー出力の読み取りが遅い場合などは、集計の一部のみが届くか、出力されずに指定された終了コードで終了する
- 「compiled」はコード生成が成功したことを表す。関数値を含む戻り値の境界判定や、呼び出し時にローカルタスクとの並行実行、組み込みや依存するユーザー定義関数の再束縛、引数の変換によって interpreter を選択した理由も、該当する関数に併記する。`FILE` より後ろに指定した `--explain-jit` はスクリプトの引数になる
- 変更後は interpreter 系テストと JIT / compile 系テストの両方で確認する

## 関数仕様の取得

`dlisp --api [NAME]` はスクリプトを実行せず、標準出力に `{"version":1,"functions":[...]}` を返す。登録された特殊形式・組み込みと公開標準ライブラリを名前順に列挙する。引数は完全一致で検索し、該当なしは空配列で終了コード 1。`-` から始まる名前は `--api=->` のようにシェルで引用する。

同梱モジュールが組み込み名の使い方を拡張する場合、既定の項目の `"extensions"` 配列に読み込み後の契約を同じ形式で収録する。例えば `dlisp --api map` で通常の2引数形とトランスデューサーを作る1引数形を確認できる。

各項目の `"name"`, `"kind"`, `"module"`, `"arguments"`, `"returns"`, `"example"` が契約を表す。引数の `[x]` は任意、`xs...` と `&rest xs` は残りの引数。module が非 null の場合は先に require する。例には外部の変数やファイルを前提にしたものがある。`"interpreter"`, `"jit"`, `"aot"` は直接呼び出しの対応可否で、マクロは展開後の式に依存する。`"top_level"` は定義・読み込み用の形式。`"compiled_function_value"` はコンパイル時にその名前を関数値として渡せるかを示す。個々の関数のコンパイル結果は `--explain-jit` で確認する。

## 実行時の診断

- `(require "core")` の `(error-data e)` は catch 変数から `:code`（既定 `:runtime-error`）、`:message`（既定は値を文字列化）、`:type`、`:value` を持つ Map を返す。投げた Map の `:code` と `:message` を優先し、元の値はそのまま保持する。エラー以外は nil
- 環境変数 `DLISP_DIAGNOSTICS=json` を指定するとスクリプト実行、コンパイル、AOT 実行ファイルの未捕捉エラーを標準エラーに JSON 1 行で報告する。終了コードは 1。成功時は診断なし。アプリの出力はそのまま。構文検査と同じ `"version"`, `"file"`, `"diagnostics"` 形式で、先頭のエラーに `"phase"` を追加する。`"code"` は `"read_error"`, `"parse_error"`, `"compile_error"`, `"link_error"`, `"runtime_error"` のいずれか。位置や元のファイル名が不明な場合は null。AOT 実行時は `"phase"` が `"aot"` になる。ユーザーコードが標準エラーに出す内容や別タスクの例外、OS による強制終了、従来のランタイムの abort、REPL とテストランナーは対象外。実行失敗時は `--explain-jit` の説明より JSON 診断を優先する
- スクリプトと REPL の未捕捉エラーは、判明した範囲でファイル名、1 起算の行・列、該当行とキャレットを標準エラー出力に表示する。列は Unicode スカラー値、キャレット位置は文字の表示幅で計算する。REPL は入力単位で行を数える
- トップレベル式と、名前で直接呼び出した関数のインタプリタ実行では、元の定義と対応する本体の式を追跡する。`require` と `load` では読み込んだソースを使う。入れ子やマクロ展開で内側の位置が不明な場合は、追跡できた外側の式を示す
- CLI が生成する AOT 実行ファイルは、未捕捉の例外が最初に伝わった最も内側の呼び出し式の位置を報告する。ファイル名、1 起算の行・Unicode スカラー値の列、0 起算の UTF-8 バイト範囲（終了位置を含まない）をコンパイル時に記録する。テキスト表示はファイル名と行・列、JSON にはバイト範囲も含む。`require` と `import` の読み込み先は解決後のパス、同梱モジュールは `<stdlib:core>` などの名前で、元ファイルを実行時に読み直さない。展開で対応が失われた式は判明する外側の式を示す。catch 節で捕捉した位置は消去し、再送出では新しい `throw` の位置を使う。位置情報のない AST から生成した部分は位置を省略できる。
- JIT 内の失敗は判明している呼出し境界までを示す。自動実行の main 関数などで位置が不明な場合は位置を省略する。診断のために式を再実行しない。catch 節が受け取る値に位置は含めない

## 構文検査
- `dlisp --check FILE [--format text|json]` は指定した UTF-8 ファイルだけをパースする。マクロ展開、依存先の読み込み、評価、JIT、AOT は行わない。名前解決や型の正しさは保証しない
- 終了コードは構文正常で `0`、読取失敗または構文エラーで `1`、引数の誤りで `2`。既定の `--format text` はエラー時だけ標準エラー出力に表示する
- `--format json` は終了コード `0` と `1` で標準出力に JSON オブジェクトを一つ返す。`"version"` は整数 `1`、`"file"` は指定したパス、`"diagnostics"` は診断の配列（正常時は空）。各診断の `"code"` は `"parse_error"` または `"read_error"`。`"message"` は表示用で文言は固定しない
- `"byte_start"` 以上 `"byte_end"` 未満が元の UTF-8 バイト範囲（0 起算）。EOF では両端がファイル長に等しい。`"line"` と `"column"` は開始位置を 1 起算で表し、CRLF は 1 改行、列は Unicode スカラー値で数える。読取失敗時は位置の 4 項目がすべて JSON の null になる

### ローカルモジュールの静的検査
- `dlisp --check FILE --modules [--format text|json]` は入口ファイルの構文検査後、トップレベルに直接書いた `import` を順にたどる。各依存先の読み取り、構文、循環、宣言、公開名、モジュール内の参照を通常の import と同じ解決処理で検査する。
- 入口では明示的な別名の重複、組み込み・特殊形式・直接の `defun` / `defvar` / `defmacro` との衝突（先行する初期値なしの `defvar` は束縛を作らない）、import 後の直接の `setq` による上書きを検出する。入口の一般式や公開名の使用箇所は検査しない。マクロ展開、`require` / `load` の追跡、初期化式の実行、JIT、AOT は行わない。
- 最初のモジュールエラーで終了コード `1` を返す。JSON は同じ version 1 で `"code"` が `"module_error"`。位置は入口ファイルの該当するトップレベル式全体を指し、依存先のエラーではメッセージに依存経路を含める。入口の読取・構文エラー、成功、引数エラーは通常の構文検査と同じ。

## ソース整形
- `dlisp --fmt FILE` は整形した原文を標準出力に返す。`dlisp --fmt-check FILE` は原文と整形結果を比較し、差があれば標準エラー出力にファイル名を表示する。どちらも UTF-8 の1ファイルだけを読み、上書き、評価、マクロ展開、依存先の読み込み、ログや履歴の作成は行わない。
- コメント、文字列、数値の綴り、引用接頭辞、重複を含む Map の全ペアを保持し、トークン間の空白だけを整える。特に `, @x` と `,@x` を区別する。
- トップレベル式を改行で区切り、式内では既存の改行を生かして括弧の深さごとに半角空白2個で字下げする。空行は連続1行までとし、空白だけの入力は空に、それ以外は末尾に改行を一つ付ける。文字列外の空白に CRLF があれば CRLF、通常は LF を使う。
- 終了コードは成功で `0`、チェック時の差分ありで `1`、引数の誤りで `2`、読取・構文・整形・出力エラーで `3`。入力にエラーがあれば整形結果は一部も出力しない。

## Lisp テスト
- `dlisp --test FILE` は専用環境に `(require "test")` を読み込み、指定ファイルのトップレベルの準備式を実行する。main 関数の自動呼出しは行わない。読取・構文・準備のエラーでは実行を中止する
- 対象は指定ファイルに直接書いた `(deftest name body...)` だけ。名前はシンボルで、本体は 1 式以上。通常の読み込みでは本体を展開・実行しない。テストは宣言順に実行し、それぞれ独立のローカルスコープを持つ。大域束縛と外部への副作用は共有される
- `(assert-eq expected actual)` は通常の等値比較を使い、`(assert-throws expr)` は捕捉可能な例外を検証する。テスト本体から例外が漏れたら失敗として報告し、次のテストを実行する。正常に返った値の真偽は判定に使わない
- 終了コードは全件成功で `0`、失敗または読取・構文・準備エラーで `1`、引数の誤りで `2`、テスト 0 件で `3`

## 深さ制限と終了コード
- パース前プリスキャンで、括弧と引用接頭辞（`'`、バッククォート、`,`、`,@`）の合計ネストが `MAX_EXPRESSION_NESTING` (4096) を超える入力は
  "expression nesting too deep" としてパースエラーになる。同様に 64 ビット符号付き整数に
  収まらない整数リテラルは "integer literal out of range" としてパースエラーになる
- interpreter / JIT の評価は同時ネスト深さ `DLISP_MAX_EVAL_DEPTH` (既定 256) を超えると
  catchable な "Maximum evaluation depth exceeded (limit N)" を返す。自己展開マクロも
  backquote 内の構文木走査も同一カウンタで停止する。既定値は 8MB メインスレッドの実測スタック限界
  (〜400ネストで overflow、256 は安全側)より低く設定されている。小スタックスレッドに
  埋め込む場合は環境変数 `DLISP_MAX_EVAL_DEPTH`、または `Interpreter::max_eval_depth`
  を小さく設定すること
- `dlisp file.lisp` (interpreter / JIT) と `dlisp compile` は成功で `0`、
  パースエラー / 評価エラー / コンパイルエラーで `1`、コマンドライン引数の誤り (clap) で `2`。
  AOT バイナリの未捕捉 throw は `1`。内部異常 (未移行の FFI 型エラーの abort 等) は非ゼロで死ぬが
  コードは安定しない
- REPL は入力途中の構文エラーから回復する。式が未完成のまま EOF に達した場合は位置を表示し、終了コード `0` で終了する
