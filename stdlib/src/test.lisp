;; Quote the entire declaration so even macro expansion of the body waits
;; for the test runner. The second item is a zero-argument lambda form.
(defmacro deftest (name &rest body)
  (list 'quote (list name (cons 'lambda (cons (list) body)))))

(defun assert-eq (expected actual)
  (if (= expected actual)
      true
      (let ((want (type-of expected)) (got (type-of actual)))
        (throw (if (= want got)
                   (str "expected " expected ", got " actual)
                   (str "expected " expected " (" want "), got " actual " (" got ")"))))))

;; Keep the assertion failure outside the catch for the expression under test.
(defmacro assert-throws (expr)
  `(if (try ,expr false (catch ignored true))
       true
       (throw "expected an exception")))
