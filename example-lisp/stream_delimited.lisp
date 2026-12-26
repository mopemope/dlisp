;; Keep records with "active" in the second column. A header is also
;; passed to the predicate, so a header such as id,status is skipped.
(defun active-row? (row)
  (and (> (count row) 1) (= (nth row 1) "active")))

(defun main ()
  (let ((args (script-args))
        (usage "dlisp stream_delimited.lisp csv|tsv input output"))
    (if (= (count args) 3)
        (let ((format (nth args 0))
              (input (nth args 1))
              (output (nth args 2)))
          (cond
            ((= format "csv") (print (filter-csv active-row? input output)))
            ((= format "tsv") (print (filter-tsv active-row? input output)))
            (true (print usage))))
        (print usage))))
