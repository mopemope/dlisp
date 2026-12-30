;; Pattern matching via (require "core")
(require "core")

;; Keep these cases before the other match expansions to exercise their
;; former collisions with the generated names.
(defun match-binding-probe ()
  [(match {:v 1} (({:v matched1} :when true) matched1) (_ :fallback))
   (let ((result5 42))
     (match {:v 1} (({:v x} :when false) x) (_ result5)))
   (let ((match6 42))
     (match :ignored (_ match6)))])

(defun classify (x)
  (match x
    (42 "the answer")
    (:ok "fine")
    ("hi" "greeting")
    (_ "other")))

(defun describe-number (n)
  (match n
    ((m :when (and (number? m) (< m 0))) "negative")
    (0 "zero")
    ((m :when (and (number? m) (> m 100))) "big")
    (m "moderate")))

(defun point-sum (p)
  (match p
    ([x y] (+ x y))
    ([x y &rest more] (+ x y (count more)))))

(defun head-tail (xs)
  (match xs
    (nil "empty")
    ([only] (list :single only))
    ([a b &rest rest] (list :many a b rest))))

(defun read-point (m)
  (match m
    ({:name n} n)
    ({:x x :y y} (+ x y))))

(defun nested (v)
  (match v
    ([{:kind k} val] (list k val))
    (other other)))

(defun guard-fallthrough (n)
  (match n
    ((x :when (and (number? x) (> x 10))) :too-big)
    ((x :when (and (number? x) (> x 5))) :medium)
    (x :small)))

;; Map entries are matched recursively. A failed guard releases its bindings.
(defun map-pattern-probe ()
  (let ((x 42) (subjects (atom 0)) (guards (atom 0)) (bodies (atom 0)))
    (let ((result
           (match (progn (swap! subjects inc) {:v 1 :extra 2})
             ({:v 2} :bad-literal)
             ({:missing nil} :bad-missing)
             (({:v x} :when (progn (swap! guards inc) false))
              (swap! bodies inc)
              :bad-guard)
             (_ (swap! bodies inc) x))))
      [result (deref subjects) (deref guards) (deref bodies)
       (match {:v nil} ({:v nil} :present))
       (match {:v :dlisp-match-missing} ({:v :dlisp-match-missing} :present))
       (match {:v {:items [1 2]}} ({:v {:items [1 3]}} :bad-nested)
                                 ({:v {:items [1 y]}} y))
       (match {:v 1} ({:v 2} :bad-literal))
       (match {:v 1}
         (({:v x} :when (= x 1)) (+ x 1)))
       (match {:v 1} (({:v x} :when true) nil) (_ :bad-nil))
       (try (match {:v 1}
              (({:v x} :when (throw x)) :bad-guard)
              (_ :bad-catch))
            (catch e (error-value e)))
       (loop [n 2]
         (match {:v n}
           (({:v x} :when (> x 0)) (recur (- x 1)))
           (_ n)))])))

(defun map-pattern-key-probe ()
  [(let ((n (atom 0)))
     [(match {:a 1}
        ({(if (= (swap! n inc) 1) :a :b) nil} :bad)
        (_ :ok))
      (deref n)])
   (let ((n (atom 0)))
     [(match {:a {:v [1 7]} :b {:v [1 99]}}
        ({(if (= (swap! n inc) 1) :a :b) {:v [1 x]}} x))
      (deref n)])
   (let ((n (atom 0)))
     [(match 1 ({(progn (swap! n inc) :a) _} :bad) (_ :ok))
      (match {:a 1}
        ({:missing {(progn (swap! n inc) :a) _}} :bad)
        (_ :ok))
      (match [0 {:a 1}]
        ([1 {(progn (swap! n inc) :a) _}] :bad)
        (_ :ok))
      (deref n)])
   (let ((order (atom 0)))
     [(match [{:a 1} {:b 2}]
        ([{(progn (reset! order (+ (* (deref order) 10) 1)) :a) a}
          {(progn (reset! order (+ (* (deref order) 10) 2)) :b) b}]
         (+ a b)))
      (deref order)])
   (try (match {:a 1}
          ({(throw :key-error) _} :bad)
          (_ :bad))
        (catch e (error-value e)))])

(defun map-pattern-pick ()
  (match {:v (lambda () 42)}
    ({:v f} f)))

(defun map-pattern-pick-nested ()
  (let ((n 40))
    (match {:v [(lambda () (+ n 3))]}
      (({:v [f]} :when true) f))))

(defun map-pattern-wide-probe ()
  (match {:k0 0 :k1 1 :k2 2 :k3 3 :k4 4 :k5 5 :k6 6 :k7 7 :k8 8 :k9 9
          :k10 10 :k11 11 :k12 12 :k13 13 :k14 14 :k15 15 :k16 16 :k17 17 :k18 18 :k19 19
          :k20 20 :k21 21 :k22 22 :k23 23 :k24 24 :k25 25 :k26 26 :k27 27 :k28 28 :k29 29
          :k30 30 :k31 31 :k32 32 :k33 33 :k34 34 :k35 35 :k36 36 :k37 37 :k38 38 :k39 39
          :k40 40 :k41 41 :k42 42 :k43 43 :k44 44 :k45 45 :k46 46 :k47 47 :k48 48 :k49 49
          :k50 50 :k51 51 :k52 52 :k53 53 :k54 54 :k55 55 :k56 56 :k57 57 :k58 58 :k59 59
          :k60 60 :k61 61 :k62 62 :k63 63 :k64 64 :k65 65 :k66 66 :k67 67 :k68 68 :k69 69
          :k70 70 :k71 71 :k72 72 :k73 73 :k74 74 :k75 75 :k76 76 :k77 77 :k78 78 :k79 79}
    ({:k0 0 :k1 1 :k2 2 :k3 3 :k4 4 :k5 5 :k6 6 :k7 7 :k8 8 :k9 9
      :k10 10 :k11 11 :k12 12 :k13 13 :k14 14 :k15 15 :k16 16 :k17 17 :k18 18 :k19 19
      :k20 20 :k21 21 :k22 22 :k23 23 :k24 24 :k25 25 :k26 26 :k27 27 :k28 28 :k29 29
      :k30 30 :k31 31 :k32 32 :k33 33 :k34 34 :k35 35 :k36 36 :k37 37 :k38 38 :k39 39
      :k40 40 :k41 41 :k42 42 :k43 43 :k44 44 :k45 45 :k46 46 :k47 47 :k48 48 :k49 49
      :k50 50 :k51 51 :k52 52 :k53 53 :k54 54 :k55 55 :k56 56 :k57 57 :k58 58 :k59 59
      :k60 60 :k61 61 :k62 62 :k63 63 :k64 64 :k65 65 :k66 66 :k67 67 :k68 68 :k69 69
      :k70 70 :k71 71 :k72 72 :k73 73 :k74 74 :k75 75 :k76 76 :k77 77 :k78 78 :k79 79} :wide-ok)
    (_ :wide-bad)))

(defun main ()
  ;; literals + wildcard
  (print (classify 42))
  (print (classify :ok))
  (print (classify "hi"))
  (print (classify 'sym))
  ;; guards, including fallthrough to later clauses
  (print (describe-number -3))
  (print (describe-number 0))
  (print (describe-number 500))
  (print (describe-number 7))
  (print (guard-fallthrough 99))
  (print (guard-fallthrough 8))
  (print (guard-fallthrough 2))
  ;; sequence patterns
  (print (point-sum [3 4]))
  (print (point-sum (list 1 2)))
  (print (head-tail nil))
  (print (head-tail [9]))
  (print (head-tail '(1 2 3 4)))
  ;; map patterns
  (print (read-point {:name "dlisp"}))
  (print (read-point {:x 2 :y 3}))
  (print (map-pattern-probe))
  (print (map-pattern-key-probe))
  (print (map-pattern-wide-probe))
  (print (match-binding-probe))
  (let ((f (map-pattern-pick))
        (g (map-pattern-pick-nested)))
    (print [(f) (g)]))
  ;; nested patterns
  (print (nested [{:kind :add} 5]))
  ;; no matching clause yields nil
  (print (match :nope
           (1 :one)
           ([a b] :pair))))
