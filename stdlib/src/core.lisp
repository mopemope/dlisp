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

;; Iterative range builder: collects [start,end) stepping by step,
;; prepending to acc and reversing once at the end.
(defun range-iter (start end step)
  (let ((acc nil)
        (curr start))
    (while (if (> step 0) (< curr end) (> curr end))
      (setq acc (cons curr acc))
      (setq curr (+ curr step)))
    (reverse acc)))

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

;; Truthy when x occurs in xs (`=` equality).
(defun member? (x xs)
  (some (lambda (y) (= y x)) xs))

;; xs without duplicates, preserving first-seen order.
(defun distinct (xs)
  (reverse
   (reduce (lambda (acc x)
             (if (member? x acc) acc (cons x acc)))
           nil
           xs)))

;; Map of element -> occurrence count.
(defun frequencies (xs)
  (reduce (lambda (acc x)
            (assoc acc x (+ 1 (get acc x 0))))
          (hash-map)
          xs))

;; Map of (f x) -> list of x's sharing that key.
(defun group-by (f xs)
  (reduce (lambda (acc x)
            (let ((k (f x)))
              (assoc acc k (append (get acc k nil) (list x)))))
          (hash-map)
          xs))

;; Merge two maps; conflicting keys are combined with (f a-val b-val).
(defun merge-with (f a b)
  (reduce (lambda (acc k)
            (if (contains? acc k)
                (assoc acc k (f (get acc k) (get b k)))
                (assoc acc k (get b k))))
          a
          (keys b)))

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
  (let ((k (nth ks i)))
    (if (= (+ i 1) (count ks))
        (assoc m k v)
        (assoc m k (assoc-in-at (get m k (hash-map)) ks (+ i 1) v)))))

;; Nested association: (assoc-in cfg [:db :host] "localhost")
(defun assoc-in (m ks v)
  (assoc-in-at m ks 0 v))

;; Internal: apply f to the value at the path and store it back.
(defun update-in-at (m ks i f)
  (let ((k (nth ks i)))
    (if (= (+ i 1) (count ks))
        (assoc m k (f (get m k)))
        (assoc m k (update-in-at (get m k (hash-map)) ks (+ i 1) f)))))

;; Nested update with a unary function: (update-in cfg [:retries] inc)
(defun update-in (m ks f)
  (update-in-at m ks 0 f))

;; Consecutive n-element chunks of coll (last chunk may be shorter).
(defun partition (n coll)
  (loop [rest coll acc nil]
    (if (empty? rest)
        (reverse acc)
        (recur (drop n rest) (cons (take n rest) acc)))))

;; Alternating elements of two collections until either runs out.
(defun interleave (a b)
  (reverse
   (loop [ra a rb b acc nil]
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
  (let ((build nil)
        (expand-clause nil)
        (expand-all nil)
        (value-slots nil))
    ;; Return the predicate expression and the binding pairs for pat.
    ;; The unchecked &rest tail only collects bindings.
    (setq build
          (lambda (pat var checked?)
            (cond
              ((symbol? pat)
               (list true (if (= pat '_) nil (list (list pat var)))))
              ((vector? pat)
               (let* ((ri (match-rest-index pat 0))
                      (fixed-end (if ri ri (count pat)))
                      (count-test (if ri `(>= (count ,var) ,fixed-end)
                                       `(= (count ,var) ,fixed-end)))
                      (preds true)
                      (bs (if ri
                              (second (build (nth pat (+ ri 1))
                                             `(drop ,fixed-end ,var) false))
                              nil))
                      (i fixed-end))
                 (while (> i 0)
                   (setq i (- i 1))
                   (let ((child (build (nth pat i) `(nth ,var ,i) checked?)))
                     (setq preds `(and ,(car child) ,preds))
                     (setq bs (append (second child) bs))))
                 (list `(and (or (list? ,var) (vector? ,var)) ,count-test ,preds)
                       bs)))
              ((map? pat)
               (let* ((ks (keys pat))
                      (i (count ks))
                      (checks nil)
                      (bs nil))
                 (while (> i 0)
                   (setq i (- i 1))
                   (let* ((key (nth ks i))
                          (key-name (if checked? (gensym "#match-key-") key))
                          (lookup `(get ,var ,key-name))
                          (value (if checked? (gensym "#match-value-") lookup))
                          (child (build (get pat key) value checked?))
                          (test (car child))
                          (bindings (second child)))
                     (when checked?
                       ;; Cache the lookup only after the key exists. Both the
                       ;; recursive predicate and the bindings use that value.
                       (when (or (not (= test true)) (not (empty-list? bindings)))
                         (setq value-slots (cons (list value nil) value-slots))
                         (setq test `(progn (setq ,value ,lookup) ,test)))
                       (setq checks
                             (cons `(let ((,key-name ,key))
                                      (and (contains? ,var ,key-name) ,test))
                                   checks)))
                     (setq bs (append bindings bs))))
                 (list (cons 'and (cons `(map? ,var) checks)) bs)))
              ;; Literal patterns compare structurally.
              (true (list `(= ,var ,pat) nil)))))
    ;; Keep each clause's cache in a private scope. The reader does not
    ;; accept '#' in names, so these temporaries cannot shadow source names.
    (setq expand-clause
          (lambda (g clause next)
            (setq value-slots nil)
            (let* ((split (match-guard-split (car clause)))
                   (core (if split (car split) (car clause)))
                   (guard (second split))
                   (body (cdr clause))
                   (built (build core g true))
                   (pred (car built))
                   (bs (second built))
                   (expanded
                    (cond
                      ((empty-list? bs)
                       `(if ,(if split `(and ,pred ,guard) pred) (progn ,@body) ,next))
                      ((not split)
                       `(if ,pred (let ,bs (progn ,@body)) ,next))
                      (true
                       ;; The guard and body share bindings. The next clause
                       ;; runs outside those bindings, even if the body yields nil.
                       (let ((matched (gensym "#match-matched-"))
                             (result (gensym "#match-result-")))
                         `(let ((,matched false))
                            (let ((,result
                                   (if ,pred
                                       (let ,bs
                                         (when ,guard
                                           (setq ,matched true)
                                           (progn ,@body)))
                                       nil)))
                              (if ,matched ,result ,next))))))))
              (if (empty-list? value-slots)
                  expanded
                  `(let ,value-slots ,expanded)))))
    ;; Expand all clauses into nested ifs ending in nil when nothing
    ;; matches.
    (setq expand-all
          (lambda (g clauses)
            (if (empty-list? clauses)
                nil
                (expand-clause g (car clauses)
                               (expand-all g (cdr clauses))))))
    (let ((g (gensym "#match-subject-")))
      `(let ((,g ,expr))
         ,(expand-all g clauses)))))
