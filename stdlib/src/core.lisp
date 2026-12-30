(defun inc (x)
  (+ x 1))

(defun dec (x)
  (- x 1))

(defun identity (x)
  x)

(defun constantly (x)
  (lambda (&rest args) x))

(defun second (xs)
  (car (cdr xs)))

(defun third (xs)
  (car (cdr (cdr xs))))

(defun zero? (x)
  (= x 0))

(defun positive? (x)
  (> x 0))

(defun negative? (x)
  (< x 0))

(defun empty-list? (xs)
  (= (count xs) 0))

(defmacro when-let (binding body)
  (let ((name (car binding))
        (expr (second binding)))
    `(let ((,name ,expr))
       (if ,name ,body nil))))

(defun thread-first-step (form acc)
  (if (list? form)
      (cons (car form) (cons acc (cdr form)))
      (list form acc)))

(defun thread-last-step (form acc)
  (if (list? form)
      (append form (list acc))
      (list form acc)))

(defmacro -> (x &rest forms)
  (if (empty-list? forms)
      x
      `(-> ,(thread-first-step (car forms) x)
           ,@(cdr forms))))

(defmacro ->> (x &rest forms)
  (if (empty-list? forms)
      x
      `(->> ,(thread-last-step (car forms) x)
            ,@(cdr forms))))

(defmacro as-> (expr name &rest forms)
  (if (empty-list? forms)
      expr
      `(let ((,name ,expr))
         (as-> ,(car forms) ,name ,@(cdr forms)))))

(defmacro some-> (x &rest forms)
  (if (empty-list? forms)
      x
      (let ((g (gensym)))
        `(let ((,g ,x))
           (if (nil? ,g)
               nil
               (some-> ,(thread-first-step (car forms) g) ,@(cdr forms)))))))

;; Splice the predicate itself from the definition scope. A symbol in
;; this position would pick up a caller-local binding at the expansion site.
;; The initializer runs once. The fallback stays outside the user's binding.
(defun expand-if-binding (binding yes no nil-only)
  (if (and (or (list? binding) (vector? binding))
           (= (count binding) 2)
           (symbol? (nth binding 0)))
      (let ((g (gensym "#binding-"))
            (name (nth binding 0))
            (expr (nth binding 1)))
        (let ((success `(let ((,name ,g)) ,yes)))
          `(let ((,g ,expr))
             ,(if nil-only
                  `(if (,nil? ,g) ,no ,success)
                  `(if ,g ,success ,no)))))
      (throw "expected a binding (name expression)")))

(defmacro if-let (binding yes no)
  (expand-if-binding binding yes no false))

(defmacro if-some (binding yes no)
  (expand-if-binding binding yes no true))

(defmacro when-some (binding body)
  (expand-if-binding binding body nil true))

;; Thread into the final argument while preserving false and zero.
(defmacro some->> (x &rest forms)
  (if (empty-list? forms)
      x
      (let ((g (gensym "#thread-")))
        (expand-if-binding (list g x)
                           `(some->> ,(thread-last-step (car forms) g) ,@(cdr forms))
                           nil true))))

;; Iterative range builder: collects [start,end) stepping by step,
;; prepending to acc and reversing once at the end.
(defun range-iter (start end step)
  (loop [acc nil curr start]
    (if (if (> step 0) (< curr end) (> curr end))
        (recur (cons curr acc) (+ curr step))
        (reverse acc))))

;; Validates arguments: integers only, non-zero step. Yields nil otherwise.
(defun range-build (start end step)
  (if (and (= (type-of start) "integer")
           (= (type-of end) "integer")
           (= (type-of step) "integer")
           (not (= step 0)))
      (range-iter start end step)
      nil))

;; (range 5) => (0 1 2 3 4)
;; (range 1 4) => (1 2 3)
;; (range 10 0 -3) => (10 7 4 1)
;; Helpers are defined above so every defun compiles eagerly on the JIT path.
(defun range (&rest args)
  (let ((argc (count args)))
    (cond ((= argc 1) (range-build 0 (first args) 1))
          ((= argc 2) (range-build (first args) (second args) 1))
          ((= argc 3) (range-build (first args) (second args) (third args)))
          (true nil))))

;; ---------------------------------------------------------------------------
;; Collection helpers (Clojure-flavoured; compiled on every path)
;; ---------------------------------------------------------------------------

;; Concatenate just the outer level, accepting lists, vectors and nil.
(defun mapcat (f xs)
  (apply append (map f xs)))

(defun reduce-kv (f initial coll)
  (cond ((nil? coll) initial)
        ((map? coll)
         (reduce (lambda (acc k) (f acc k (get coll k))) initial (keys coll)))
        ((vector? coll)
         (reduce (lambda (acc i) (f acc i (nth coll i))) initial (range (count coll))))
        (true (throw "reduce-kv expects a map, vector or nil"))))

;; Preserve the original payload for recovery, including false, nil and maps.
(defun error-data (err)
  (if (error? err)
      (let* ((v (error-value err))
             (fields (if (map? v) v {}))
             (kind (type-of v)))
        (hash-map :code (get fields :code :runtime-error)
                  :message (get fields :message (str v))
                  :type (cond ((= kind "boolean") "bool")
                              ((= kind "cons") "list")
                              ((= kind "closure") "function")
                              (true kind))
                  :value v))
      nil))

;; Discard only nil results. In particular, keep false and integer zero.
(defun keep (f xs)
  (filter (lambda (x) (not (nil? x))) (map f xs)))

(defun keep-indexed (f xs)
  (filter (lambda (x) (not (nil? x))) (map-indexed f xs)))

(defun remove (pred xs)
  (filter (lambda (x) (not (pred x))) xs))

;; Let every own the traversal so a predicate can recur to its caller.
;; The private index advances only over the unmatched prefix.
(defun find-index (pred xs)
  (if (or (list? xs) (vector? xs))
      (let ((index (local-cell 0)))
        (if (every (lambda (x)
                     (if (pred x) false (do (index (+ (index) 1)) true)))
                   xs)
            nil
            (index)))
      (every pred xs)))

(defun count-while (pred xs)
  (let ((i (find-index (lambda (x) (not (pred x))) xs)))
    (if (nil? i) (count xs) i)))

(defun take-while (pred xs)
  (take (count-while pred xs) xs))

(defun drop-while (pred xs)
  (drop (count-while pred xs) xs))

(defun split-with (pred xs)
  (let ((n (count-while pred xs)))
    [(take n xs) (drop n xs)]))

(defun split-at (n xs)
  [(take n xs) (drop n xs)])

(defun not-empty (xs)
  (if (empty? xs) nil xs))

(defun string-blank? (s)
  (or (nil? s) (empty? (string-trim s))))

;; Assemble the parts first to avoid repeatedly copying the accumulated text.
(defun string-join (sep xs)
  (if (string? sep)
      (apply str
             (reverse (reduce (lambda (parts x)
                                (if (nil? parts)
                                    (list x)
                                    (cons x (cons sep parts))))
                              nil xs)))
      (throw "string-join requires a string separator")))

(defun read-lines (path)
  (let ((text (read-file path)))
    (if (nil? text) nil (string-lines text))))

(defun json-lines-parse (text)
  (apply vector
         (map-indexed
           (lambda (i line)
             (try (json-parse line)
                  (catch err
                    (let ((message (error-value err)))
                      (throw (if (= message "HTTP handler cancelled") message
                                 (format "json-lines-parse line {}: {}" (+ i 1) message)))))))
           (string-lines text))))

;; String literals preserve source line endings. Take only the final LF
;; even when this module was checked out with CRLF.
(defun json-lines-stringify (xs)
  (let* ((newline "
")
         (lf (char-at newline (- (string-length newline) 1))))
    (apply str
           (map-indexed
             (lambda (i value)
               (try (str (json-stringify value) lf)
                    (catch err
                      (let ((message (error-value err)))
                        (throw (if (= message "HTTP handler cancelled") message
                                   (format "json-lines-stringify line {}: {}" (+ i 1) message)))))))
             xs))))

(defun read-json-lines (path)
  (let ((text (read-file path)))
    (if (nil? text) nil (json-lines-parse text))))

(defun write-json-lines (path xs)
  (write-file path (json-lines-stringify xs)))

(defun sum (xs)
  (reduce + 0 xs))

(defun sum-by (f xs)
  (reduce (lambda (total x) (+ total (f x))) 0 xs))

(defun index-by (f xs)
  (reduce (lambda (m x) (assoc m (f x) x)) {} xs))

(defun frequencies-by (f xs)
  (reduce (lambda (m x)
            (let ((k (f x)))
              (assoc m k (+ 1 (get m k 0)))))
          {} xs))

(defun distinct-by (f xs)
  (cond ((nil? xs) nil)
        ((or (vector? xs) (list? xs))
         (let* ((state (reduce (lambda (state x)
                                 (let ((seen (nth state 0)) (k (f x)))
                                   (if (contains? seen k)
                                       state
                                       [(assoc seen k true) (conj (nth state 1) x)])))
                               [{} []] xs))
                (out (nth state 1)))
           (if (vector? xs) out (append out))))
        (true (filter f xs))))

;; Pair up to the shorter input. The last occurrence of a key wins.
(defun zipmap (ks vs)
  (reduce (lambda (m pair) (assoc m (first pair) (second pair)))
          (hash-map)
          (zip ks vs)))

;; Truthy when x occurs in xs (`=` equality).
(defun member? (x xs)
  (some (lambda (y) (= y x)) xs))

;; If a caller changes how membership is tested, we must still compare
;; against all earlier values and preserve the order of those calls.
(defvar *distinct-ops* {[= member? + get assoc] true})

(defun distinct (xs)
  (if (not (/= *distinct-ops* {[= member? + get assoc] true}))
      ;; Map keys are stricter than =. Numeric conversion only selects
      ;; candidates. Check = even if two large integers round alike.
      ;; Composite values may contain mixed numbers, so share a bucket.
      (let ((state
             (reduce (lambda (state x)
                       (let* ((seen (nth state 0))
                              (key (cond ((number? x) (+ 0.0 x))
                                         ((or (string? x) (keyword? x) (symbol? x)) x)
                                         (true nil)))
                              (bucket (get seen key)))
                         (if (and bucket (or (= (car bucket) x) (member? x (cdr bucket))))
                             state
                             [(assoc seen key (cons x bucket)) (cons x (nth state 1))])))
                     [{} nil] xs)))
        (reverse (nth state 1)))
      (reverse
       (reduce (lambda (acc x) (if (member? x acc) acc (cons x acc))) nil xs))))

;; Map of element -> occurrence count.
(defun frequencies (xs)
  (reduce (lambda (acc x)
            (assoc acc x (+ 1 (get acc x 0))))
          (hash-map)
          xs))

;; Prepend, then restore input order unless every key was unique.
(defun group-by (f xs)
  (let ((groups (reduce (lambda (acc x)
                          (let ((k (f x)))
                            (assoc acc k (conj (get acc k nil) x))))
                        (hash-map) xs)))
    (if (= (count groups) (count xs)) groups (map-vals reverse groups))))

;; Merge two maps; conflicting keys are combined with (f a-val b-val).
(defun merge-with (f a b)
  (reduce (lambda (acc k)
            (if (contains? acc k)
                (assoc acc k (f (get acc k) (get b k)))
                (assoc acc k (get b k))))
          a
          (keys b)))

;; Missing paths and stored nil are distinct, even through a vector.
(defun get-in-or (m ks fallback)
  (let ((n (count ks)))
    (loop [value m i 0]
      (if (= i n)
          value
          (let ((key (nth ks i)))
            (if (contains? value key)
                (recur (get value key) (+ i 1))
                fallback))))))

;; Internal: walk the path positionally instead of slicing it.
(defun get-in-at (m ks i)
  (if (= i (count ks))
      m
      (let ((k (nth ks i)))
        (if (contains? m k)
            (get-in-at (get m k) ks (+ i 1))
            nil))))

;; Nested lookup: (get-in user [:address :city]); a missing key yields nil.
(defun get-in (m ks)
  (get-in-at m ks 0))

;; Internal: rebuild nested maps along the path, setting leaf to v.
(defun assoc-in-at (m ks i v)
  (let ((k (nth ks i)) (size (count ks)))
    (cond ((>= i size) (throw "assoc-in requires a non-empty path"))
          ((= (+ i 1) size) (assoc m k v))
          (true (assoc m k (assoc-in-at (get m k (hash-map)) ks (+ i 1) v))))))

;; Nested association: (assoc-in cfg [:db :host] "localhost")
(defun assoc-in (m ks v)
  (assoc-in-at m ks 0 v))

;; Internal: apply f to the value at the path and store it back.
(defun update-in-at (m ks i f)
  (let ((k (nth ks i)) (size (count ks)))
    (cond ((>= i size) (throw "update-in requires a non-empty path"))
          ((= (+ i 1) size) (assoc m k (f (get m k))))
          (true (assoc m k (update-in-at (get m k (hash-map)) ks (+ i 1) f))))))

;; Nested update with a unary function: (update-in cfg [:retries] inc)
(defun update-in (m ks f)
  (update-in-at m ks 0 f))

;; Consecutive n-element chunks of coll (last chunk may be shorter).
(defun partition (n coll)
  ;; A permissive replacement for either comparison must not let a
  ;; non-integer through now that drop no longer checks each chunk.
  (if (and (= (type-of n) "integer")
           (not (/= (type-of n) "integer"))
           (> n 0))
      (cond ((empty? coll) nil)
            ((or (vector? coll) (list? coll))
             ;; The vector buffer has constant-time count. Convert each
             ;; finished chunk once for list input, including the short tail.
             (let* ((vec (vector? coll))
                    (state (reduce (lambda (state x)
                                     (let ((chunk (conj (nth state 0) x))
                                           (acc (nth state 1)))
                                       (if (>= (count chunk) n)
                                           [[] (cons (if vec chunk (append chunk)) acc)]
                                           [chunk acc])))
                                   [[] nil] coll))
                    (tail (nth state 0))
                    (acc (nth state 1)))
               (reverse (if (empty? tail)
                            acc
                            (cons (if vec tail (append tail)) acc)))))
            ;; The optional clojure library can drop from a lazy sequence,
            ;; but that unpartitioned tail is not a valid result here.
            (true (throw "drop second argument must be a list or vector")))
      (throw "partition requires a positive integer size")))

;; Alternating elements of two collections until either runs out.
(defun interleave (a b)
  (reverse
   ;; Convert each vector once so first/rest can advance through both lists.
   (loop [ra (if (vector? a) (append a) a)
          rb (if (vector? b) (append b) b)
          acc nil]
     (if (or (empty? ra) (empty? rb))
         acc
         (recur (rest ra) (rest rb)
                (cons (first rb) (cons (first ra) acc)))))))

;; Truthy when pat can serve as a literal pattern.
(defun match-literal-pattern? (pat)
  (or (number? pat)
      (string? pat)
      (keyword? pat)
      (= (type-of pat) "bool")
      (nil? pat)))

;; Index of the `&rest` marker in sequence pattern ps from i onward, or nil.
(defun match-rest-index (ps i)
  (cond ((>= i (count ps)) nil)
        ((= (nth ps i) '&rest) i)
        (true (match-rest-index ps (+ i 1)))))

;; (pat :when guard) -> (core guard); otherwise nil.
(defun match-guard-split (pat)
  (if (and (list? pat)
           (= (count pat) 3)
           (= (second pat) :when))
      (list (car pat) (third pat))
      nil))

;; ---------------------------------------------------------------------------
;; Pattern matching (`match`)
;;
;; Syntax: (match expr (pattern body...)+)
;;
;; Patterns:
;;   _                   wildcard, matches anything without binding
;;   name                binds the matched value to name
;;   42 "s" :kw t nil    literal patterns (structural equality via `=`)
;;   [p0 p1]             sequence pattern over lists/vectors
;;   [p0 p1 &rest r]     fixed elements plus the remaining tail
;;   {:k p}              map pattern; every key must be present
;;   (pat :when guard)   matches pat only while guard is truthy
;;
;; Nested patterns compose freely, e.g. [{:name n} x].
;; The scrutinee is evaluated exactly once; a failed guard falls through
;; to later clauses. When no clause matches, the form yields nil.
;; Guards are only recognised at the head of a clause; quoted list
;; literals compare structurally instead of acting as patterns.
;; ---------------------------------------------------------------------------

(defmacro match (expr &rest clauses)
  ;; The expansion helpers below are local lambdas on purpose: they build
  ;; quasiquoted ASTs, which no codegen path lowers. Keeping them inside
  ;; the macro body means they are never registered in the global
  ;; environment, so the eager JIT compilation set stays free of them and
  ;; every execution path sees identical behaviour.
  ;; Pass build to itself for nested patterns. Each result holds ordered
  ;; checks followed by the user bindings, including an unchecked &rest.
  (let* ((build
          (lambda (self pat var checked?)
            (cond
              ((symbol? pat)
               (list nil (if (= pat '_) nil (list (list pat var)))))
              ((vector? pat)
               (let* ((ri (match-rest-index pat 0))
                      (has-rest (not (nil? ri)))
                      (end (if has-rest ri (count pat)))
                      (size (if has-rest `(>= (count ,var) ,end) `(= (count ,var) ,end)))
                      (tail (if has-rest
                                (second (self self (nth pat (+ ri 1)) `(drop ,end ,var) false))
                                nil)))
                 (loop [i end checks nil bs tail]
                   (if (> i 0)
                       (let* ((j (- i 1))
                              (child (self self (nth pat j) `(nth ,var ,j) checked?)))
                         (recur j (append (car child) checks) (append (second child) bs)))
                       (list (when checked?
                               (cons `(or (list? ,var) (vector? ,var)) (cons size checks)))
                             bs)))))
              ((map? pat)
               (loop [ks (reverse (keys pat)) checks nil bs nil]
                 (if (empty? ks)
                     (list (when checked? (cons `(map? ,var) checks)) bs)
                     (let* ((key (car ks))
                            (key-name (if checked? (gensym "#match-key-") key))
                            (lookup `(get ,var ,key-name))
                            (value (if checked? (gensym "#match-value-") lookup))
                            (child (self self (get pat key) value checked?))
                            (tests (car child))
                            (bindings (second child))
                            (steps
                              (cond
                                ((not checked?) nil)
                                ((and (empty-list? tests) (empty-list? bindings))
                                 (cons `(let ((,key-name ,key))
                                          (contains? ,var ,key-name))
                                       checks))
                                ;; Check presence before sharing the lookup
                                ;; between nested tests and destructuring.
                                (true
                                 (cons [key-name key]
                                       (cons `(contains? ,var ,key-name)
                                             (cons [value lookup] (append tests checks))))))))
                       (recur (cdr ks) steps (append bindings bs))))))
              (true (list (if checked? (list `(= ,var ,pat)) nil) nil)))))
         ;; Sequential initializers keep wide patterns shallow. Each check
         ;; gates later lookups, whose lexical names also track JIT returns.
         (expand-checks
          (lambda (checks success)
            (loop [steps checks bindings nil passed true]
              (if (empty? steps)
                  (if (empty-list? bindings)
                      success
                      `(let* ,(reverse bindings) (if ,passed ,success nil)))
                  (let ((step (car steps)))
                    (if (vector? step)
                        (recur (cdr steps)
                               (cons (list (nth step 0) `(if ,passed ,(nth step 1) nil)) bindings)
                               passed)
                        (let ((flag (gensym "#match-passed-")))
                          (recur (cdr steps)
                                 (cons (list flag `(and ,passed ,step)) bindings)
                                 flag))))))))
         (g (gensym "#match-subject-"))
         (expand-clause
          (lambda (next clause)
            (let* ((split (match-guard-split (car clause)))
                   (core (if split (car split) (car clause)))
                   (guard (second split))
                   (body `(progn ,@(cdr clause)))
                   (built (build build core g true))
                   (checks (car built))
                   (bs (second built)))
              (if (or (some vector? checks) (and split (not (empty-list? bs))))
                  ;; Wrap success so a nil or false body still wins. The
                  ;; next clause runs outside the pattern's bindings.
                  (let* ((result (gensym "#match-result-"))
                         (success [body])
                         (guarded (if split `(when ,guard ,success) success))
                         (bound (if (empty-list? bs) guarded `(let ,bs ,guarded))))
                    `(let ((,result ,(expand-checks checks bound)))
                       (if ,result (apply (lambda (x) x) ,result) ,next)))
                  (let ((pred (cons 'and (if split (append checks (list guard)) checks)))
                        (bound (if (empty-list? bs) body `(let ,bs ,body))))
                    `(if ,pred ,bound ,next)))))))
    `(let ((,g ,expr))
       ,(reduce expand-clause nil (reverse clauses)))))

;; Set operations preserve the input versions.
(defun union (a b)
  (reduce conj a (set-items b)))

(defun intersection (a b)
  (set (filter (lambda (x) (contains? b x)) (set-items a))))

(defun difference (a b)
  (reduce disj a (set-items b)))

;; The updater runs outside the cell locks. A failed version check retries
;; the whole computation with fresh values, including the returned result.
(defun transact! (cells f)
  (loop [snapshot (txn-snapshot cells)]
    (let ((proposal (txn-apply f (nth snapshot 1))))
      (if (txn-commit! cells (nth snapshot 0) (nth proposal 0))
          (nth proposal 1)
          (recur (txn-snapshot cells))))))

(defun swap! (cell f &rest args)
  (if (atom? cell)
      (transact! [cell]
        (lambda (old)
          (let ((next (apply f old args)))
            [[next] next])))
      (throw "swap! requires an atom")))

(defun transact-refs! (cells f)
  (if (every ref? cells)
      (transact! cells f)
      (throw "dosync requires refs")))

;; Each attempt sees immutable snapshots. An optional third name exposes
;; a fresh cell for the proposed value, committed only on success.
(defmacro dosync (bindings &rest body)
  (if (and (list? bindings) (> (count bindings) 0)
           (every (lambda (binding)
                    (and (list? binding) (symbol? (car binding))
                         (or (= (count binding) 2)
                             (and (= (count binding) 3) (symbol? (third binding))))))
                  bindings))
      (let* ((names (map car bindings))
             (refs (map second bindings))
             (writes (filter (lambda (b) (= (count b) 3)) bindings))
             (locals (append names (map third writes)))
             (result (gensym)))
        (if (= (count (set locals)) (count locals))
            `(transact-refs! ,(apply vector refs)
               (lambda (,@names)
                 (let ,(map (lambda (b) (list (third b) (list local-cell (car b)))) writes)
                   (let ((,result (do ,@body)))
                     ,(vector (apply vector (map (lambda (b)
                                                  (if (= (count b) 3) (list 'apply (third b) nil) (car b)))
                                                bindings))
                              result)))))
            (throw "duplicate dosync binding")))
      (throw "dosync requires ((name ref [cell]) ...)")))

(defun sleep-until (deadline)
  (sleep (remaining-ms deadline))
  nil)

(defun after-ms (ms f &rest args)
  (let ((deadline (deadline-ms ms)))
    (task (lambda ()
            (sleep-until deadline)
            (apply f args)))))

(defun every-ms (ms f &rest args)
  (if (and (= (type-of ms) "integer") (> ms 0))
      (task (lambda ()
              (while true
                (sleep ms)
                (apply f args))))
      (throw "every-ms requires a positive integer interval")))

;; The body receives the handle. Always request cancellation and wait
;; for cleanup before returning or propagating an exception.
(defun call-with-task (child body)
  (let ((result (try (body child)
                     (catch e
                       (cancel child)
                       (join child)
                       (throw (error-value e))))))
    (cancel child)
    (join child)
    result))

(defmacro with-task (binding &rest body)
  (if (and (list? binding) (>= (count binding) 2) (symbol? (first binding)))
      `(call-with-task (task ,@(rest binding)) (lambda (,(first binding)) ,@body))
      (throw "with-task requires (name function args...)")))

;; Function combinators. Only the rightmost function in a composition
;; receives the original arguments. The other functions are unary.
(defun comp (&rest fs)
  (cond
    ((empty? fs) identity)
    ((empty? (cdr fs)) (car fs))
    (true
      (let ((order (reverse fs)))
        (lambda (&rest args)
          ;; Each result is the entire argument list for the next step.
          (car (reduce (lambda (xs f) (list (apply f xs))) args order)))))))

(defun partial (f &rest prefix)
  (if (empty? prefix)
      f
      (lambda (&rest args) (apply f (append prefix args)))))

(defun complement (f)
  (lambda (&rest args) (not (apply f args))))

(defun juxt (f &rest fs)
  (let ((functions (cons f fs)))
    (lambda (&rest args)
      (reduce (lambda (out g) (conj out (apply g args))) [] functions))))

(defun fnil (f x &rest more)
  (when (> (count more) 2)
    (throw "fnil requires one to three defaults"))
  (let ((defaults (cons x more))
        (minimum (if (empty? more) 1 2)))
    (lambda (&rest args)
      (when (< (count args) minimum)
        (throw "fnil received too few arguments"))
      (apply f (map-indexed (lambda (i arg)
                              (if (nil? arg) (nth defaults i) arg))
                            args)))))

;; Each pair gets a fresh binding so skipped steps preserve the previous
;; value, and later tests always run after the previous step.
(defun expand-conditional-thread (step expr clauses)
  (when (/= (% (count clauses) 2) 0)
    (throw "conditional threading requires test/form pairs"))
  (loop [remaining clauses acc expr]
    (if (empty? remaining)
        acc
        (let ((v (gensym "#thread-")))
          (recur (cdr (cdr remaining))
                 `(let ((,v ,acc))
                    (if ,(car remaining) ,(step (second remaining) v) ,v)))))))

(defmacro cond-> (expr &rest clauses)
  (expand-conditional-thread thread-first-step expr clauses))

(defmacro cond->> (expr &rest clauses)
  (expand-conditional-thread thread-last-step expr clauses))

(defmacro doto (expr &rest forms)
  (let ((v (gensym "#doto-")))
    `(let ((,v ,expr))
       ,@(map (lambda (form) (thread-first-step form v)) forms)
       ,v)))

;; Resolve collection operations in core's environment, even under eval.
;; Build from the inside out. Only :while can disable a binding's body.
;; Keep user expressions in the caller's loop scope so recur still works.
(defun expand-comprehension (bindings body collect)
  (unless (and (vector? bindings) (> (count bindings) 0)
               (= (% (count bindings) 2) 0) (not (keyword? (nth bindings 0))))
    (throw "for and doseq require a vector of binding pairs"))
  (let* ((result (if collect (gensym "#result-") nil))
         (bind (lambda (pattern expr inner)
                 (cond
                   ((symbol? pattern) `(let ((,pattern ,expr)) ,inner))
                   ((and (vector? pattern) (every symbol? pattern))
                    (let* ((v (gensym "#tuple-"))
                           (pairs (map-indexed (lambda (i name) `(,name (,nth ,v ,i)))
                                               (append pattern))))
                      `(let ((,v ,expr)) (let ,pairs ,inner))))
                   (true (throw "expected a name or a vector of names")))))
         (initial (if collect
                      `(do (,result (,conj (,result) ,body)) true)
                      `(do ,@body true))))
    (loop [i (count bindings) inner initial]
      (if (= i 0)
          (if collect
              `(let ((,result (,local-cell []))) ,inner (,result))
              `(do ,inner nil))
          (let ((key (nth bindings (- i 2)))
                (expr (nth bindings (- i 1))))
            (recur (- i 2)
              (cond
                ((= key :when) `(if ,expr ,inner true))
                ((= key :while) `(if ,expr ,inner false))
                ((= key :let)
                 (unless (and (vector? expr) (= (% (count expr) 2) 0))
                   (throw ":let requires a vector of binding pairs"))
                 (loop [j (count expr) form inner]
                   (if (= j 0)
                       form
                       (recur (- j 2) (bind (nth expr (- j 2)) (nth expr (- j 1)) form)))))
                ((keyword? key) (throw "unknown comprehension modifier"))
                (true
                 (let ((xs (gensym "#items-"))
                       (item (gensym "#item-"))
                       (active (gensym "#active-"))
                       (k (gensym "#key-")))
                   `(let ((,xs ,expr) (,active (,local-cell true)))
                      (dolist (,item (cond
                                       ((,map? ,xs) (map (lambda (,k) [,k (,get ,xs ,k)]) (,keys ,xs)))
                                       ((,set? ,xs) (,set-items ,xs))
                                       (true ,xs)))
                        (when (,active) (,active ,(bind key item inner))))
                      true))))))))))

(defmacro doseq (bindings &rest body)
  (expand-comprehension bindings body false))

;; Like the other dlisp collection transforms, for is eager.
(defmacro for (bindings expr)
  (expand-comprehension bindings expr true))
