;; Opt-in because first/rest/cons/take/drop acquire sequence semantics
;; and map/filter/reduce acquire new arities in this module.
(require "core")

;; Only macro expansion reads this table. A generated function name cannot
;; be shadowed by the caller's local bindings, even in compiled functions.
(defvar *clojure-ops* {})
(defmacro clojure-op (key params &rest body)
  (let ((op (gensym "#clojure-")))
    (setq *clojure-ops* (assoc *clojure-ops* key op))
    `(defun ,op ,params ,@body)))

(defun callable? (x)
  (let ((t (type-of x)))
    (or (= t "function") (= t "closure"))))

;; A suspended step caches either nil (end) or [value tail]. Keep the
;; end marker separate from the value so nil, false and 0 are all data.
(defun lazy-seq? (x)
  (and (map? x) (callable? (get x :dlisp-lazy-step))))

;; A private, single-owner reference for values that can contain
;; evaluator closures. Unlike an atom it never transfers a callback to
;; another runtime. Reading takes no arguments, writing takes one.
;; Expand in the owning function so an interpreted writer can always
;; accept evaluator-only values, even when other helpers are compiled.
(defmacro clojure-slot (value)
  (let ((updates (gensym "#updates-")))
    `(lambda (&rest ,updates)
       (if ,updates (setq ,value (car ,updates)) ,value))))

(defmacro clojure-cell (initial)
  (let ((value (gensym "#value-")))
    `(let ((,value ,initial)) (clojure-slot ,value))))

(defun make-lazy-step (thunk)
  ;; Store either the pending thunk or its result. Successful realization
  ;; releases the thunk, and an exception leaves it available for retry.
  (let ((status (atom :pending)) (payload (clojure-slot thunk)))
    (hash-map :dlisp-realized (lambda () (= (deref status) :done))
              :dlisp-lazy-step
              (lambda ()
                (when (= (deref status) :busy)
                  (throw "recursive lazy sequence realization"))
                (unless (= (deref status) :done)
                  (reset! status :busy)
                  (try (payload ((payload)))
                       (catch err
                         (reset! status :pending)
                         (throw (error-value err))))
                  (reset! status :done))
                (payload)))))

(defun realized? (xs)
  (if (lazy-seq? xs)
      ((get xs :dlisp-realized))
      (throw "realized? expects a lazy sequence")))

(defun seq-step (xs)
  (cond ((lazy-seq? xs) ((get xs :dlisp-lazy-step)))
        ((vector? xs) (seq-step (append xs)))
        ((list? xs) (if (empty? xs) nil [(car xs) (cdr xs)]))
        (true (throw "expected a list, vector, nil or lazy sequence"))))

(clojure-op :lazy (f)
  (make-lazy-step (lambda () (seq-step (f)))))

;; Construct syntax in functions closed over the definition environment.
;; With explicit eval, macro bodies themselves run in the caller's scope.
(defun expand-lazy-seq (ops body)
  `(,(get ops :lazy) (lambda ,(list) ,@body)))

(defmacro lazy-seq (&rest body)
  (expand-lazy-seq *clojure-ops* body))

(defun lazy-cons (x xs)
  (make-lazy-step (lambda () [x xs])))

(defun seq (xs)
  (cond ((lazy-seq? xs) (if (nil? (seq-step xs)) nil xs))
        ((vector? xs) (not-empty (append xs)))
        ((list? xs) (not-empty xs))
        (true (throw "seq expects a list, vector, nil or lazy sequence"))))

(defun first (xs)
  (cond ((list? xs) (car xs))
        ((vector? xs) (nth xs 0))
        (true (nth (seq-step xs) 0))))

(defun rest (xs)
  (if (list? xs) (cdr xs) (nth (seq-step xs) 1)))

(defun next (xs)
  (seq (rest xs)))

(defun cons (x xs)
  (cond ((lazy-seq? xs) (lazy-cons x xs))
        ((list? xs) (conj xs x))
        (true (list x xs))))

(defun iterate (f x)
  (lazy-cons x (lazy-seq (iterate f (f x)))))

(defun check-seq-count (n)
  (unless (and (= (type-of n) "integer") (>= n 0))
    (throw "expected a non-negative integer")))

(defun repeat-from (n f)
  (lazy-seq
    (unless (= n 0)
      (lazy-cons (f) (repeat-from (if (nil? n) nil (dec n)) f)))))

(defun repeatedly (n-or-f &rest args)
  (cond ((nil? args) (repeat-from nil n-or-f))
        ((cdr args) (throw "repeatedly expects an optional count and a function"))
        (true (check-seq-count n-or-f) (repeat-from n-or-f (car args)))))

(defun repeat (n-or-x &rest args)
  (cond ((nil? args) (repeat-from nil (constantly n-or-x)))
        ((cdr args) (throw "repeat expects an optional count and a value"))
        (true (check-seq-count n-or-x) (repeat-from n-or-x (constantly (car args))))))

(defun lazy-map (f xs)
  (make-lazy-step
    (lambda ()
      (let ((step (seq-step xs)))
        (when step [(f (nth step 0)) (lazy-map f (nth step 1))])))))

;; Keep user callbacks in the caller's recur scope. A loop around pred,
;; rf or a lazy thunk would intercept cross-function recur in the evaluator.
(defun lazy-filter (pred xs)
  (make-lazy-step
    (lambda ()
      (let ((step (clojure-cell (seq-step xs))))
        (while (and (step) (not (pred (nth (step) 0))))
          (step (seq-step (nth (step) 1))))
        (when (step) [(nth (step) 0) (lazy-filter pred (nth (step) 1))])))))

;; A reduced value can be passed through multiple nested transducers.
(defun reduced (x)
  (hash-map :dlisp-reduced (lambda () x)))

(defun reduced? (x)
  (and (map? x) (callable? (get x :dlisp-reduced))))

(defun ensure-reduced (x)
  (if (reduced? x) x (reduced x)))

(defun unreduced (x)
  (if (reduced? x) ((get x :dlisp-reduced)) x))

(defun seq-reduce (rf init xs)
  (let ((acc (clojure-cell init)))
    (if (lazy-seq? xs)
        (let ((step (clojure-cell (seq-step xs))))
          (while (step)
            (acc (rf (acc) (nth (step) 0)))
            (step (if (reduced? (acc)) nil (seq-step (nth (step) 1))))))
        (every (lambda (x)
                 (acc (rf (acc) x))
                 (not (reduced? (acc)))) xs))
    (unreduced (acc))))

(defun reduce-seq (rf xs)
  (let ((step (seq-step xs)))
    (if step (seq-reduce rf (nth step 0) (nth step 1)) (rf))))

(defun completing (rf &rest finish)
  (when (> (count finish) 1) (throw "completing takes at most one completion function"))
  (let ((complete (if finish (car finish) identity)))
    (lambda (&rest args)
      (if (= (count args) 1) (complete (car args)) (apply rf args)))))

;; Only the two-argument step changes. Init and completion pass through.
(defun mapping (f)
  (lambda (rf)
    (lambda (&rest args)
      (if (= (count args) 2)
          (rf (car args) (f (second args)))
          (apply rf args)))))

(defun filtering (pred)
  (lambda (rf)
    (lambda (&rest args)
      (if (and (= (count args) 2) (not (pred (second args))))
          (car args)
          (apply rf args)))))

;; Allocate the counter per application, so a transformation is reusable.
(defun taking (n)
  (check-seq-count n)
  (lambda (rf)
    (let ((left (atom n)))
      (lambda (&rest args)
        (cond ((/= (count args) 2) (apply rf args))
              ((= (deref left) 0) (reduced (car args)))
              (true
               (let ((result (apply rf args)))
                 (if (= (reset! left (dec (deref left))) 0)
                     (ensure-reduced result)
                     result))))))))

(defun dropping (n)
  (check-seq-count n)
  (lambda (rf)
    (let ((left (atom n)))
      (lambda (&rest args)
        (if (and (= (count args) 2) (> (deref left) 0))
            (do (reset! left (dec (deref left))) (car args))
            (apply rf args))))))

(defun transduce (xf rf &rest args)
  (unless (or (= (count args) 1) (= (count args) 2))
    (throw "transduce expects xf, rf, optional init and input"))
  (let ((init (if (cdr args) (car args) (rf)))
        (xs (if (cdr args) (second args) (car args)))
        (step (xf rf)))
    (step (seq-reduce step init xs))))

(defun into (to &rest args)
  (cond ((= (count args) 1) (seq-reduce conj to (car args)))
        ((= (count args) 2) (transduce (car args) (completing conj) to (second args)))
        (true (throw "into expects a target, optional transducer and input"))))

(defun doall (xs)
  (into [] xs))

;; Pull only until the next output is available. A single step (including
;; completion) may emit zero, one, or multiple values.
(defun lazy-pull (pull)
  ;; A stateful step cannot be rolled back. A failed read must never
  ;; retry the same transformer with a partially advanced state.
  (let ((failure (clojure-cell nil)))
    (lazy-seq
      (when (failure) (throw (error-value (failure))))
      (let ((out (try (pull) (catch err (failure err) (throw (error-value err))))))
        (when out (lazy-cons (car out) (lazy-pull pull)))))))

(defun sequence (xf xs)
  ;; The cursor holds the unread input, buffered output and completion flag.
  ;; As in seq-reduce, while leaves the caller's recur target intact.
  (let ((rf (xf (completing conj))) (cursor (clojure-cell [xs nil false])))
    (lazy-pull
      (lambda ()
        (while (and (empty? (nth (cursor) 1)) (not (nth (cursor) 2)))
          (let ((step (seq-step (nth (cursor) 0))))
            (cursor
              (if step
                  (let ((out (rf [] (nth step 0))))
                    (if (reduced? out)
                        [nil (append (rf (unreduced out))) true]
                        [(nth step 1) (append out) false]))
                  [nil (append (rf [])) true]))))
        (let* ((state (cursor)) (pending (nth state 1)))
          (unless (empty? pending)
            (cursor [(nth state 0) (cdr pending) (nth state 2)])
            pending))))))

(clojure-op :map (f xs)
  (if (lazy-seq? xs)
      (lazy-map f xs)
      (map-indexed (lambda (i x) (f x)) xs)))

(clojure-op :filter (pred xs)
  (cond ((lazy-seq? xs) (lazy-filter pred xs))
        ((nil? xs) nil)
        (true
         (let ((out (into [] (filtering pred) xs)))
           (if (vector? xs) out (append out))))))

(defun take (n &rest inputs)
  (check-seq-count n)
  (cond ((nil? inputs) (taking n))
        ((cdr inputs) (throw "take expects a count and optional input"))
        ((nil? (car inputs)) nil)
        ((not (or (list? (car inputs)) (vector? (car inputs)) (lazy-seq? (car inputs))))
         (throw "take expects a list, vector, nil or lazy sequence"))
        (true
          (let* ((xs (car inputs))
                 (out (if (= n 0) [] (into [] (taking n) xs))))
            (if (list? xs) (append out) out)))))

(defun drop (n &rest inputs)
  (check-seq-count n)
  (cond ((nil? inputs) (dropping n))
        ((cdr inputs) (throw "drop expects a count and optional input"))
        ((nil? (car inputs)) nil)
        ((vector? (car inputs)) (into [] (dropping n) (car inputs)))
        ((lazy-seq? (car inputs)) (sequence (dropping n) (car inputs)))
        ((list? (car inputs))
          (loop [tail (car inputs) left n]
            (if (and (> left 0) tail)
                (recur (cdr tail) (dec left))
                (if (nil? tail) (list) tail))))
        (true (throw "drop expects a list, vector, nil or lazy sequence"))))

(clojure-op :mapping (f) (mapping f))
(clojure-op :filtering (pred) (filtering pred))
(clojure-op :reduce (rf init xs) (seq-reduce rf init xs))
(clojure-op :fold (rf xs) (reduce-seq rf xs))

(defun expand-seq-call (ops key f inputs)
  (append (list (get ops key) f) inputs))

(defmacro map (f &rest inputs)
  (expand-seq-call *clojure-ops* (if inputs :map :mapping) f inputs))

(defmacro filter (pred &rest inputs)
  (expand-seq-call *clojure-ops* (if inputs :filter :filtering) pred inputs))

(defun expand-reduce (ops rf args)
  (expand-seq-call ops (if (cdr args) :reduce :fold) rf args))

(defmacro reduce (rf &rest args)
  (expand-reduce *clojure-ops* rf args))

;; Protocols dispatch on the first argument. Normalise runtime names to
;; the spellings used by type-of in the interpreter.
(defun protocol-type (x)
  (let ((kind (type-of x)))
    (cond ((= kind "boolean") "bool")
          ((= kind "cons") "list")
          ((= kind "closure") "function")
          ((lazy-seq? x) "lazy-seq")
          (true kind))))

(defun protocol-key (kind)
  (cond ((keyword? kind)
         (let ((s (str kind))) (substring s 1 (string-length s))))
        ((string? kind) kind)
        ((nil? kind) "nil")
        (true (throw "expected a type keyword or string"))))

;; The method table can contain evaluator closures. Check every signature
;; before replacing a type's implementation, including on re-extension.
(defun make-protocol (signatures)
  (let ((table (clojure-cell {})))
    (hash-map
      :lookup (lambda (kind) (let ((entries (table))) (get entries kind (get entries "default"))))
      :extend (lambda (kind impls)
                (unless (and (= (count signatures) (count impls))
                             (every (lambda (key) (callable? (get impls key))) signatures))
                  (throw "protocol implementation does not match its signatures"))
                (table (assoc (table) (protocol-key kind) impls))
                nil))))

(defun satisfies? (protocol x)
  (not (nil? ((get protocol :lookup) (protocol-type x)))))

(defun protocol-fn (protocol method)
  (lambda (&rest args)
    (when (nil? args) (throw "a protocol method needs a receiver"))
    (let* ((kind (protocol-type (car args)))
           (impls ((get protocol :lookup) kind))
           (f (get impls [method (count args)])))
      (unless f (throw (str "no implementation of " method " for " kind " at this arity")))
      (apply f args))))

(defun expand-defprotocol (name methods)
  (unless (and (symbol? name) methods) (throw "defprotocol requires a name and methods"))
  (loop [remaining methods signatures [] definitions [] seen {}]
    (if (empty? remaining)
        `(do (defvar ,name (make-protocol ',signatures)) ,@definitions)
        (let ((method (car remaining)))
          (unless (and (list? method) (symbol? (car method)) (cdr method)
                       (/= name (car method)) (not (contains? seen (car method))))
            (throw "expected a distinct protocol method with parameter lists"))
          (let* ((m (car method))
                 (add-signature
                  (lambda (sigs params)
                    (unless (and (or (vector? params) (list? params)) (> (count params) 0)
                                 (every symbol? params) (not (member? '&rest params)))
                      (throw "each protocol signature requires a receiver and fixed parameters"))
                    (let ((key [m (count params)]))
                      (when (member? key sigs) (throw "duplicate protocol arity"))
                      (conj sigs key)))))
            (recur (cdr remaining)
                   (reduce add-signature signatures (cdr method))
                   (conj definitions `(defvar ,m (protocol-fn ,name ',m)))
                   (assoc seen m true)))))))

(defmacro defprotocol (name &rest methods)
  (expand-defprotocol name methods))

(clojure-op :extend (protocol kind &rest pairs)
  ((get protocol :extend) kind (apply hash-map pairs)))

(defun expand-extend-type (ops kind groups)
  (unless groups (throw "extend-type requires a protocol"))
  (let ((type-name (gensym "#type-")))
    (loop [remaining groups calls []]
      (if (empty? remaining)
          `(let ((,type-name ,kind)) ,@calls)
          (let ((protocol (car remaining)))
            (unless (symbol? protocol) (throw "expected a protocol name"))
            (let ((impls
                   (loop [forms (cdr remaining) pairs [] seen {}]
                     (if (and forms (list? (car forms)))
                         (let* ((method (car forms)) (m (car method))
                                (params (second method)) (body (cdr (cdr method))))
                           (unless (and (symbol? m) (or (vector? params) (list? params))
                                        (> (count params) 0) (every symbol? params)
                                        (not (member? '&rest params)) body)
                             (throw "expected a protocol implementation with fixed parameters and a body"))
                           (let ((key [m (count params)]))
                             (when (contains? seen key) (throw "duplicate protocol implementation"))
                             (recur (cdr forms)
                                    (conj (conj pairs (list 'quote key)) `(lambda ,(append params) ,@body))
                                    (assoc seen key true))))
                         [forms pairs]))))
              (recur (nth impls 0)
                     (conj calls `(,(get ops :extend) ,protocol ,type-name ,@(nth impls 1))))))))))

(defmacro extend-type (kind &rest groups)
  (expand-extend-type *clojure-ops* kind groups))

(defun expand-extend-protocol (protocol groups)
  (unless groups (throw "extend-protocol requires a type"))
  (loop [remaining groups calls []]
    (if (empty? remaining)
        `(do ,@calls)
        (let* ((kind (car remaining))
               (parts (split-with list? (cdr remaining)))
               (methods (nth parts 0)))
          (recur (nth parts 1) (conj calls `(extend-type ,kind ,protocol ,@methods)))))))

(defmacro extend-protocol (protocol &rest groups)
  (expand-extend-protocol protocol groups))

;; Store direct parents only. Walk the graph with a work list, visiting
;; a shared ancestor once even when a type has several paths to it.
(defun ancestors-in (graph child)
  (loop [todo (list child) seen #{}]
    (if (empty? todo)
        seen
        (let* ((parents (set-items (get graph (car todo) #{})))
               (fresh (remove (lambda (parent) (contains? seen parent)) parents)))
          (recur (reduce conj (cdr todo) fresh)
                 (reduce conj seen fresh))))))

(defun isa-in? (graph child parent)
  (cond ((= child parent) true)
        ((and (vector? child) (vector? parent) (= (count child) (count parent)))
         (loop [i 0]
           (cond ((>= i (count child)) true)
                 ((isa-in? graph (nth child i) (nth parent i)) (recur (inc i)))
                 (true false))))
        (true (contains? (ancestors-in graph child) parent))))

(defun derive-in (graph child parent)
  (unless (and (or (keyword? child) (symbol? child)) (or (keyword? parent) (symbol? parent)))
    (throw "derive expects two keywords or symbols"))
  (when (isa-in? graph parent child) (throw "cyclic derivation"))
  (assoc graph child (conj (get graph child #{}) parent)))

(defvar *hierarchy* {})

(clojure-op :isa (graph child parent) (isa-in? graph child parent))
(clojure-op :derive (graph child parent) (derive-in graph child parent))
(clojure-op :underive (graph child parent)
  ;; Only derive-in may introduce keys. A removal must never retain an
  ;; arbitrary argument (in particular, a callback) in the hierarchy.
  (if (contains? graph child)
      (assoc graph child (disj (get graph child) parent))
      graph))

(defun expand-hierarchy (ops action child parent)
  (let ((expr `(,(get ops action) *hierarchy* ,child ,parent)))
    (if (= action :isa) expr `(do (setq *hierarchy* ,expr) nil))))

(defmacro derive (child parent)
  (expand-hierarchy *clojure-ops* :derive child parent))

(defmacro underive (child parent)
  (expand-hierarchy *clojure-ops* :underive child parent))

(defmacro isa? (child parent)
  (expand-hierarchy *clojure-ops* :isa child parent))

;; Choose the unique method that dominates every other matching key.
;; Never resolve ambiguity by relying on map iteration order.
(defun resolve-method (table graph prefs key fallback)
  (if (contains? table key)
      (get table key)
      (let ((matches (filter (lambda (k) (isa-in? graph key k)) (keys table))))
        (if (empty? matches)
            (get table fallback)
            (let ((best (filter (lambda (k)
                                  (every (lambda (other)
                                           (or (isa-in? graph k other)
                                               (contains? (get prefs k #{}) other)))
                                         matches))
                                matches)))
              (unless (= (count best) 1) (throw "ambiguous multimethod dispatch"))
              (get table (first best)))))))

;; A multifn keeps a live table. A saved reference to :invoke sees later
;; installs and removals, and dispatch receives the original arguments once.
(defun make-multifn (dispatch fallback hierarchy)
  (let ((table (clojure-cell {}))
        (prefs (clojure-cell {}))
        (dispatch-fn (if (keyword? dispatch)
                         (lambda (x) (get x dispatch))
                         dispatch)))
    (unless (callable? dispatch-fn) (throw "defmulti requires a dispatch function or keyword"))
    (let ((lookup (lambda (key) (resolve-method (table) (hierarchy) (prefs) key fallback))))
      (hash-map
        :invoke (lambda (&rest args)
                  (let* ((key (apply dispatch-fn args)) (f (lookup key)))
                    (unless f (throw (str "no method for dispatch value " key)))
                    (apply f args)))
        :lookup lookup
        :methods (lambda () (table))
        :prefer (lambda (x y)
                  (when (or (isa-in? (hierarchy) y x) (contains? (get (prefs) y #{}) x))
                    (throw "conflicting method preference"))
                  (prefs (assoc (prefs) x (conj (get (prefs) x #{}) y)))
                  nil)
        :install (lambda (key f) (table (assoc (table) key f)) nil)
        :remove (lambda (key) (table (dissoc (table) key)) nil)))))

(defvar *multifns* {})

(clojure-op :multi (registry name op)
  (unless (contains? registry name) (throw (str "unknown multimethod " name)))
  (get (get registry name) op))

(defun expand-defmulti (name dispatch options)
  (unless (and (symbol? name)
               (or (nil? options) (and (= (count options) 2) (= (car options) :default))))
    (throw "defmulti expects name, dispatch and optional :default value"))
  (let ((mf (gensym "#multi-")) (fallback (if options (second options) :default)))
    `(defvar ,name
       (let ((,mf (make-multifn ,dispatch ,fallback (lambda ,(list) *hierarchy*))))
         (setq *multifns* (assoc *multifns* ',name ,mf))
         (get ,mf :invoke)))))

(defmacro defmulti (name dispatch &rest options)
  (expand-defmulti name dispatch options))

(defun expand-defmethod (ops name key params body)
  (unless (and (symbol? name) (or (vector? params) (list? params)) body)
    (throw "defmethod expects a name, dispatch value, parameters and a body"))
  `((,(get ops :multi) *multifns* ',name :install) ,key (lambda ,(append params) ,@body)))

(defmacro defmethod (name key params &rest body)
  (expand-defmethod *clojure-ops* name key params body))

(defun expand-method-call (ops name action &rest args)
  `((,(get ops :multi) *multifns* ',name ,action) ,@args))

(defmacro methods (name)
  (expand-method-call *clojure-ops* name :methods))

(defmacro get-method (name key)
  (expand-method-call *clojure-ops* name :lookup key))

(defmacro prefer-method (name x y)
  (expand-method-call *clojure-ops* name :prefer x y))

(defmacro remove-method (name key)
  (expand-method-call *clojure-ops* name :remove key))
