# Interpreter / JIT / AOT Parity Map

Use this as a routing aid, not as source of truth. Verify current code before editing.

## Source of truth for compiled builtins
`core/src/codegen/mod.rs` の `COMPILED_BUILTINS` が唯一の dispatch 一覧。
JIT gating (`forms/defun.rs`) と AOT 事前チェック (`compiler.rs`) はこれを参照する。

## Interpreter surface
- Special forms are registered in `core/src/forms/registry.rs`; `defmacro` is handled in `core/src/interpreter.rs`.
- Builtins are registered in `core/src/builtins/mod.rs`.
- Interpreter support does not imply JIT/AOT support.

## Compiled builtin dispatch
Compiled builtin names are listed in `COMPILED_BUILTINS` (`core/src/codegen/mod.rs`) and lowered in `core/src/codegen/forms/builtins.rs`.

Currently represented compiled builtins include:
- Arithmetic/comparison: `+`, `-`, `*`, `/`, `%`, `mod`, `>`, `<`, `=`, `>=`, `<=`, `/=`
- Core values/collections: `print`, `not`, `list`, `cons`, `car`, `first`, `cdr`, `rest`, `vector`, `nth`, `count`, `conj`, `hash-map`, `assoc`, `get`, `keys`, `vals`, `contains?`, `dissoc`, `merge`, `select-keys`
- List helpers: `append`, `reverse`, `last`, `butlast`, `flatten`, `take`, `drop`, `zip`, `empty?`
- Strings/types: `str`, `string-length`, `substring`, `string-append`,
  `string-split`, `string-replace`, `string-upper`, `string-lower`,
  `string-trim`, `string-trim-left`, `string-trim-right`,
  `string-starts-with?`, `string-ends-with?`, `string-contains?`,
  `string-index-of`, `string->number`, `number->string`, `char-at`,
  `nil?`, `list?`, `number?`, `string?`, `symbol?`, `keyword?`, `vector?`, `map?`, `type-of`
- Higher-order/runtime-backed: `apply`, `sort-by`, `map`, `filter`, `reduce`, `some`, `every`, `find`, `for-each`, `map-indexed`, `map-keys`, `map-vals`, `update`
- IO/sys/os subset: `read-file`, `write-file`, `read-line`, `read-stdin`, `file-exists?`, `is-dir?`, `is-file?`, `list-dir`, `delete-file`, `getenv`, `setenv`, `cwd`, `set-cwd`, `args`, `script-args`, `exit`, `sh`, `sleep`
- JSON: `json-parse`, `json-stringify`

Compiled special forms include:
- Binding/functions: `let`, `let*`, `local-cell`, `defvar`, `lambda`
- Control: `if`, `progn`, `do`, `when`, `unless`, `and`, `or`, `cond`,
  `while`, `dotimes`, `dolist`, `loop` / `recur`. Evaluate all recur operands
  before rebinding. The back edge ends the block, so enclosing expressions
  must finish in unreachable code. Operand exceptions go to the active
  handler. The loop itself reports arity errors outside its body's handlers.
  See `cli/tests/runtime_parity_tests/control_flow.rs`.
- Quoting/concurrency: `quote`, `spawn`
- Errors: `try` / `throw` (sentinel propagation; see below)

When lowering malformed forms to catchable errors, keep the JIT gate and
closure capture analysis in sync. Both use `analyzed_args` for operands
that can be skipped immediately. For bindings, analyze initializers in
evaluation order and stop at the first invalid pattern. Test inside a
lambda as well, since an unused name can otherwise become a linker import.

Map literals retain all pairs through expansion. The evaluator and compiled
code evaluate key then value in source order, stopping at the first throw.
Later equal keys replace earlier values. Quoted pairs become data without
executing their contents. See `map_literal_evaluates_all_pairs_once_in_source_order`
and `map_literal_keeps_overwritten_expressions_in_both_modes`.

Map lookup and presence share strict key comparison. Map equality uses
strict key lookup and public `=` for values, including nil. The compiled
stdlib `merge-with`, `get-in`, and the `match` Map pattern use `contains?`
to distinguish presence from the stored value. Lambda keys use their source
form and the identity of the captured lexical scope. Explicit empty List values retain their type
across compiled collection operations.

Compiled function identities remain available as Map keys. The JIT can exchange
closures through `jit_runner::Bridge` without loading a module. Check standalone
closures with arguments, immutable captures and explicit local cells. In `core/src/jit/live.rs`,
the finalized entry selects the capture layout, while the Map key identifies
the function. Verify both after rebinding. Relinking caches factories by
syntax and supplies the current callees on each call. Keep the original
handle for an explicit cell when recovering the evaluator scope. Check descendants and shadowing, distinct factory invocations and
writes through an interpreter-only target. Force GC with a live sibling and
discarded instances to check the lifetime of evaluator-only values.
For cycles through shared slots check `core/src/jit/live/cycles.rs` and
`runtime/src/gc/cycles.rs`. Test recursion through a saved sibling and a
persistent collection alias before checking that discarded instances release
their roots. Conservative GC can retain a few stack references. Verify indirect calls through function arguments,
`nth`, `get` and `apply`. Never return a private adapter as a function value. Test both directions,
including functions nested in collections and thrown values. With `clojure`,
check dispatch after registration changes via `core/src/jit/values.rs` and
`cli/tests/explain_jit_tests.rs`. Top-level declarations still bind evaluator
names. The hierarchy and method registry use shared, GC-traced slots.

For standalone scripts, test shared `defvar` slots across function redefinitions,
including declarations that unblock pending functions. Only unresolved
`defun` bindings enter the retry batch. Calls beyond eight ABI slots use
the generated closure adapter. Check both empty and nonempty `&rest`.
Use `--explain-jit` for observed call boundaries and clear the evaluator
body in parity tests to prove the machine code ran.

Retain the evaluator for closure-bearing returns with unstable user links
and for callbacks that can block cooperative tasks. Return analysis follows the arguments that can reach the result
through named helpers and local lambdas, including `&rest` and calls resolved
by later definitions. A call through an unknown function value can return
one of its arguments. The analysis follows condition-only `cond` branches,
loop bindings across `recur`, and thrown values received by `catch`.
Local tasks share the return analysis of compiled functions
in their session. Map pattern lookups are lexical initializers so return analysis
can follow closures bound by `match`. The result bridge reports an unsupported
value when conversion fails after a compiled function runs. Compiled indirect
calls validate Lisp arity and pass remaining arguments as the `&rest` list.

## Interpreter-only by default
Builtins absent from `COMPILED_BUILTINS` are interpreter-only. The JIT gate
keeps such functions on the interpreter automatically; AOT compilation fails
with an explicit error naming the function and builtin.

All registered builtins support direct calls. The numeric helpers, `sort`,
`format`, `gensym`, `print-str`, `println` and `eprintln` use their compiled
function-value adapters. `exec` uses the same runtime entry as `sh`.
`range` used to be an interpreter-only builtin; it now lives in the bundled
stdlib (`stdlib/src/core.lisp`) as Lisp code and compiles on every path.

AOT supports `eval` in lambdas and named functions referenced as values.
Top-level and direct-call-only uses are rejected. The JIT accepts dynamic
`eval` in retained module callbacks. Quoted forms use lexical codegen after
validation. Dynamic forms use the bounded evaluator in
`runtime/src/callback_eval.rs` on both paths. See
`local_imports_eval_callbacks_match_jit_and_aot` and the `aot_eval_` tests
in `cli/tests/integration_tests.rs`. Calls to `macroexpand`, `load`, `require`
and `defmacro` that survive expansion are still rejected by codegen.

## Error handling (try / throw) on compiled paths
`try`/`throw` compile on every path via sentinel propagation
(`runtime/src/errors.rs`):
- `throw` stores the thrown value in thread-local state and returns a
  reserved sentinel pointer (`dlisp_throw_sentinel`).
- User call sites (`compile_function_call`, `compile_indirect_call`) compare
  the result against the sentinel and escape: jump to the innermost `try`
  catch block, or return the sentinel out of the current function.
- `try` registers its catch block on `ctx.try_frames` while the body is
  compiled; the handler takes the pending value, wraps it in an error
  marker (`dlisp_make_error`), and binds the catch variable — matching the
  interpreter's `Value::Error` wrapper.
- The JIT boundary in `core/src/interpreter/apply.rs` converts a throw
  raised *during the call* (transition on `dlisp_thrown_pending`, not the
  absolute flag — a stale flag from a swallowed higher-order-callback throw
  must not poison unrelated calls) into
  `EvalFailure::Message("DLISP_THROW")` + `interpreter.last_error` so an
  enclosing interpreter `try` can catch it without re-running the body.
- A catch-less `try` escapes to the enclosing try's catch block when one
  exists (the frame stack is popped before the escape target is chosen) and
  otherwise returns the sentinel out of the current function, matching the
  interpreter's outward bubbling. `(try)` evaluates to nil on all paths.
- The AOT entry returns an uncaught throw from top-level initialization
  before invoking user `main`. The runtime entry shim (`run_user_main_wrapper`
  in `runtime/src/task.rs`) reports uncaught throws from initialization or
  user `main` as `Error in main: DLISP_THROW` and exits with status 1.
- The JIT gate treats the trailing `(catch var handler...)` clause of `try`
  as structure (not a call); the catch variable is scoped to the handler
  body. `test_jit_gate_compiles_try_catch` pins this.
- Caught values print as `<error v>`; `type-of` returns `"error"`.

Limitations (compile-time safe, but documented):
- An uncaught `throw` in a spawned task (OS thread) is reported as
  "Uncaught throw in spawned task" and cleared; it cannot be caught by a
  `try` in another task.
- Arithmetic (`+`, `-`, `*`, `/`, `%`, `mod`), `nth`, and compiled IO/`sh` errors
  use the same sentinel propagation. Other runtime FFI type errors may still
  abort; their migration remains future work.

## Arithmetic and IO runtime parity

- Arithmetic uses checked integer operations on every path, including unary
  negation and `MIN / -1` / `MIN % -1`. Errors carry strings: `Arguments must
  be numbers`, `Division by zero`, or `Integer overflow`.
- Numeric arguments evaluate left to right before the arithmetic fold. Each
  runtime result escapes through `escape_on_thrown` before another fold step.
  `+` folds from integer 0, preserving the interpreter's signed-zero behavior.
  `dlisp_require_number` validates unary `-` / `*`; empty `+` / `*` return 0 / 1.
- `read-file`, `write-file`, `read-line`, `read-stdin`, file predicates, `list-dir`, `delete-file`, and `sh` use sync std IO on compiled paths.
  The interpreter selects cooperative execution before calling a function
  that may reach `read-line`, `read-stdin`, or `write-file` while peers
  spawned by the evaluator are pending or running in the same session.
  The spawned interpreters share compiled function dependency information.
- AOT registers user function signatures early for `read-line`, `read-stdin`,
  `write-file`, `script-args`, `json-parse`, and `json-stringify` so forward definitions of those names
  take precedence over their builtins. When one of these bindings changes,
  JIT callers that depend on the prior binding use the evaluator.
- JSON conversion preserves signed 64-bit integers and finite floats.
  Type, syntax, and depth errors escape through the same sentinel on both compiled paths.
- In value position, `json-parse` and `json-stringify` resolve to callable runtime
  closures after checking lexical and user-defined bindings. Their argument
  count errors also propagate through indirect and higher-order calls.
- `sh` returns the same keyword-keyed map on every path. Arguments evaluate
  left to right. Runtime output/error strings use GC-owned storage.
- IO errors escape through the sentinel, with no interpreter replay. All paths
  reject NUL from stdin, `read-file`, and command output. Compiled string
  literals with NUL fail code generation before any file operation runs.
- The interpreter and its JIT share CLI application arguments. AOT startup
  initializes `script-args` from the arguments following the executable name.
- Regression coverage: `core/tests/runtime_error_parity_tests.rs` checks
  actual JIT compilation and pure interpreter results;
  `cli/tests/runtime_parity_tests.rs` checks CLI/AOT output, errors, exit
  status, and side effects in child processes.

## Collection callbacks

- `dlisp_apply` expands the final collection once, then dispatches through the checked list entry. `dlisp_sort_by` uses the same stable key ordering as the interpreter.
- Check `cli/tests/agent_tools.rs`, `agent_` cases in `runtime_parity_tests.rs`, and `example-lisp/agent_tools.lisp` for catalog, JSON failures, and collection parity.

- `runtime/src/builtin_values.rs` and its adapters cover every registered native
  function in value position, including names without direct lowering.
  `TRACKED_COMPILED_BUILTINS` looks up their original interpreter bindings
  from `install`. JSON uses its own constructors. Check `builtin_value_tests`
  and `catalog_builtin_values_compile_together` when adding names.
- AOT source positions travel from `compile_located` to `core/src/codegen/locations.rs`.
  Check the failure edges for both explicit throws and propagated sentinels.
  `cli/tests/agent_tools.rs` covers duplicate expressions, catches and modules.
- `call_callback` checks the callback on the first actual application.
  Rest arguments and arity mismatches use the checked list entry. This
  includes `map-indexed`, `map-keys` and `map-vals`. For `update`, validate with
  `dlisp_update_get` before evaluating extra arguments, then use the checked
  indirect call and `dlisp_map_assoc`.
- The collection cases in `cli/tests/runtime_parity_tests.rs` check interpreter,
  JIT and both AOT modes. `example-lisp/collection_pipeline.lisp` combines
  indexed filtering, map transforms, `zipmap` and reduction.

## Higher-order builtins propagate throws (verified parity)

Throws inside callbacks passed to `map`/`filter`/`reduce`/`some`/`every`/
`find`/`for-each` used to be swallowed on compiled paths (the runtime
helpers integrated the sentinel into their result and `reduce` could feed
it into later callback calls). They now match the interpreter:

- Every runtime helper (`runtime/src/higher_order.rs`) compares each
  callback result against the throw sentinel and returns it immediately.
- The higher-order lowerings route the FFI result through
  `escape_on_thrown` like user call sites
  (`compile_binary_builtin_with_throw_escape` /
  `compile_ternary_builtin_with_throw_escape` in
  `core/src/codegen/forms/builtins.rs`), present on the JIT and AOT paths
  alike.
- A caught HOF throw leaves no stale pending flag, so an unrelated later
  throw still surfaces (`test_jit_hof_catch_does_not_poison_later_throws`).
- All seven helpers raise a catchable error for a non-collection after
  evaluating arguments in order and before invoking the callback. The
  collection is the third argument of `reduce` and the second of the others.
  Nil, empty lists and empty vectors skip callbacks. `every` returns true
  for all three. See `higher_order_invalid_collections_reach_catch` in
  `core/tests/runtime_error_parity_tests.rs` (pure interpreter and verified
  JIT) and `cli/tests/runtime_parity_tests.rs` (also runs both AOT builds).
- `map` reports non-callable callbacks for nonempty inputs as catchable
  errors. It roots its input and retains callback results
  in a GC-managed vector while preserving the returned collection type.
- Regression tests: `runtime/src/verify_tests.rs`
  (`test_higher_order_helpers_propagate_throws`, all seven helpers) and
  `core/tests/jit_parity_tests.rs`
  (`test_jit_hof_throw_is_caught_by_enclosing_try`,
  `test_jit_hof_throws_are_caught_for_every_helper`,
  `test_jit_hof_throw_without_catch_reports_dlisp_throw`,
  `test_jit_hof_throw_paths_match_interpreter`).

## Builtin errors and binding patterns

Arithmetic, IO, `nth`, and list access errors are catchable on all paths.
`car` and `cdr` accept nil and lists. List patterns in `let` and `let*`
require a list, including at each nested pattern. Each initializer is checked
before the next one runs. An empty directory yields an empty list.
See `cli/tests/runtime_parity_tests/compiled_calls.rs` for all four modes.

## Concurrent output

- Concurrent `spawn` output: compiled tasks run on OS threads, so stdout
  writes can interleave between the text and its newline. The interpreter's
  cooperative scheduler keeps each `(print ...)` atomic. Line content is
  identical; ordering/interleaving is not guaranteed in either path.
  Pinned by the order-insensitive comparison for `spawn.lisp` in
  `cli/tests/parity_golden_tests.rs`.

Comparison builtins (`>`, `<`, `=`, `>=`, `<=`, `/=`) return `Bool` on all
paths (unified; previously the interpreter returned Integer 1/0 for
`>`, `<`, `=`). Byte-exact interpreter-vs-AOT parity for all bundled
examples except spawn interleaving is enforced by
`cli/tests/parity_golden_tests.rs`.

Avoid relying on error divergences inside functions that get JIT/AOT
compiled.

## Parity fixes (verified)
These previously diverged and now match the interpreter; regression tests
live in `core/tests/jit_parity_tests.rs`,
`cli/tests/integration_tests.rs` (vector/collection and loop parity), and
`runtime/src/verify_tests.rs`:
- `dlisp_vector_count`: walks lists, reads vector and map lengths, counts Unicode scalars and treats nil as 0
- `dlisp_map` / `dlisp_filter` / `dlisp_reduce`: support vectors (shape
  preserved) and canonical truthiness (Int 0 falsy)
- `dlisp_some` / `dlisp_every` / `dlisp_find` / `dlisp_for_each`: compiled
  lowerings matching the interpreter special forms
- `dlisp_eq`: deep equality on lists and vectors
- `nth`: supports lists, vectors, and nil, and raises catchable errors for
  negative or non-integer indices and unsupported collection types. An empty
  list used as an index is rendered as nil in the error
- `get`: returns the default for missing vector indices and preserves stored
  nil values. A nil or empty list collection returns the default
- Vector and map literals propagate exceptions from their elements or entries.
  `list` evaluates arguments left to right and stops at the first exception
- `dlisp_vector_to_list`: vector→list normalization used by `dolist`
- `dotimes`: evaluates the count once and checks it with `dlisp_require_dotimes_count`
  before comparing integers. Invalid counts raise catchable errors. Shadowing
  the local variable leaves the iteration counter unchanged.
- `dolist`: evaluates its collection once, accepts lists, vectors, and nil,
  and raises a catchable error for other input types before entering the body.
- Vector literal lowering no longer reads a result from the void-returning
  `dlisp_vector_push`
- `while` / `dotimes` / `dolist`: Cranelift loop lowering in
  `core/src/codegen/forms/control.rs`

## JIT gate fixes (verified)
`find_uncompiled_call` (`core/src/forms/defun.rs`) previously rejected
functions that are perfectly compilable, silently keeping them on the
interpreter. Fixed false positives, pinned by
`test_jit_gate_accepts_let_loops_and_higher_order_forms`:
- `let` / `let*` binding names were treated as unresolved calls; binding
  heads are now locals and only init expressions are scanned as calls
- `lambda` parameter names were treated as unresolved calls inside the
  lambda body
- Env-unbound names in `COMPILED_BUILTINS` (the higher-order forms live in
  the interpreter registry, not the environment) were treated as
  unresolved; they now lower via codegen like any other compiled builtin

Compiled lambdas scan `let*` initializers with the preceding bindings in scope
and `let` initializers in the enclosing scope. This keeps the Map `match`
expansion's temporary bindings local to the lambda. Closures capture immutable
bindings by value. For `loop`, `dotimes` and `dolist`, check both the captured
value and the closure Map key across iterations. Each iteration creates a new
lexical scope. A method can capture its iteration variable directly.
Check shared state through explicit `atom` or `local-cell` values, including
the evaluator boundary for cells that retain callbacks.

## Builtin name shadowing
AOT registers forward signatures for names in `TRACKED_COMPILED_BUILTINS`.
The JIT checks these bindings before dispatch. Test lexical shadowing and
forward definitions separately.

## Concurrency builtins (chan / send / recv / try-recv / close, atom family)
Value-level semantics are identical on every path by construction: the
interpreter builtins and the compiled lowerings call the same runtime FFI
(`runtime/src/concurrency.rs`), whose state lives in GC-allocated blocks so
queued values stay traced. A bounded send waits for capacity. Closing
wakes blocked senders and receivers. A closed channel returns false from
`send`. Invalid channel arguments raise catchable errors.

Interpreter handles and worker arguments hold `gc::Root` guards while
outside traced memory. The last owner releases the root. Raw pointers in
Rust containers need the same guard.

Interpreted channel waits use `channel_op_async`. Register for changes
before rechecking readiness to avoid missing a send, receive or close.
Both `await` and `join` wake all waiters on completion. Cancellable scopes
also check for cancellation periodically. A queued Lisp nil is a delivered
message. Compiled
`recv` uses the blocking `dlisp_chan_recv`. Both paths observe the message
and closed state under a single lock. The C entry point `dlisp_chan_poll`
retains its nil-on-timeout behavior.

When another task is running or pending on the same local executor, the
JIT boundary selects cooperative evaluation for functions that may call
`recv`, bounded sends, select or task waits, including callbacks in sets. It does this before the body runs, so
side effects occur once. With no local peers the compiled path remains
available. See `cli/tests/explain_jit_tests.rs` and `core/tests/concurrency_tests.rs`.

## Adding a compiled builtin (checklist)
1. runtime FFI export in `runtime/src/<feature>.rs` (+ `lib.rs` re-export)
2. symbol registration in `core/src/jit.rs`
3. signature declaration + field in `core/src/codegen/builtins.rs`
4. lowering arm in `core/src/codegen/forms/builtins.rs`
5. name added to `COMPILED_BUILTINS` (`core/src/codegen/mod.rs`)
6. dummy symbol in `core/tests/jit_phase3_tests.rs` + compile test
7. behavior check via REPL defun (auto-JIT) and AOT compile

`scripts/check_codegen_parity.py` statically verifies steps 1-5 stay in sync,
including explicit JIT bindings for every codegen runtime import.

## Experimental local imports

Literal top-level `import` and module-only `export` are resolved before
lowering. The evaluator and AOT share the dependency graph and closed name
resolution in `core/src/forms/modules.rs`. AOT emits initializers once and
does not open imported files at runtime. See `core/tests/require_tests.rs`
and the `local_imports` CLI integration tests. Legacy `require` uses a
separate cache.

## Defining stdlib functions instead of builtins
Interpreter-only surface can move to `stdlib/src/core.lisp` as Lisp code;
`(require "core")` forms are compiled into AOT output by
`collect_required_module` (`core/src/compiler.rs`). Constraints learned from
the `range` migration:
- Prefer a clear callee-before-caller order when practical. `defun` eagerly
  attempts JIT and `retry_pending_jit_functions` retries unresolved definitions
  as a batch; forward references alone do not prove a function is unsupported.
  Verify the final `jit_code` rather than relying on definition order.
- `nth` supports vectors and lists with the same index and error behavior on
  interpreter and compiled paths. See `core/src/builtins/vector.rs` and
  `runtime/src/vectors.rs`.
- Check current lowering and the JIT gate for each form used by stdlib
  defuns. `try` and `throw` support compiled paths (see Error handling above);
  do not classify them as interpreter-only. Unsupported forms still require
  an explicit interpreter-only decision or a compiled implementation.
- Preserve each function's existing neutral-value/error contract. Explicit
  `throw` is catchable on compiled paths; runtime FFI type errors may still
  abort (see the documented error divergences above).

## Runtime export check
- Runtime exported symbols: `rg -n "extern \"C\" fn dlisp_" runtime/src`
- Codegen declarations: `rg -n "declare_function\\(\"dlisp_" core/src/codegen`
- Lowering dispatch: match arms in `core/src/codegen/forms/builtins.rs`

## Known limitation: cross-function recur
Interpreter `recur` escapes dynamically, so a helper called from inside a
`loop` can recur the caller's loop. Compiled code resolves `recur` against
the compile-time loop stack; a `recur` inside a lambda/defun with no
lexically enclosing `loop` fails codegen ("recur outside loop"), which makes
the JIT gate keep such functions on the interpreter and makes AOT reject the
function. Keep `recur` lexically inside its `loop` for compiled paths.
