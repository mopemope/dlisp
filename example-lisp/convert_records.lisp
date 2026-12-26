;; dlisp convert_records.lisp csv json-lines rows.csv rows.jsonl header
;; dlisp convert_records.lisp json-lines tsv rows.jsonl rows.tsv header
;; dlisp convert_records.lisp tsv csv rows.tsv rows.csv
(defun main ()
  (let* ((args (script-args))
         (n (count args)))
    (cond
      ((= n 4)
        (print (apply convert-records args)))
      ((and (= n 5) (= (nth args 4) "header"))
        (print (convert-records (nth args 0) (nth args 1)
                                (nth args 2) (nth args 3) :header)))
      (true
        (print "dlisp convert_records.lisp from to input output [header]")))))
