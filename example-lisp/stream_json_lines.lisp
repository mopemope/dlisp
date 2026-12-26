;; Read JSON objects with a numeric "score". The output contains just
;; the scores, one per line. Use distinct input and output files.
(defun export-scores (input output)
  (map-json-lines (lambda (row) (get row "score")) input output))

(defun main ()
  (let ((paths (script-args)))
    (if (= (count paths) 2)
        (let* ((output (nth paths 1))
               (rows (export-scores (first paths) output))
               (total (reduce-json-lines + 0 output)))
          (print [rows total]))
        (print "dlisp stream_json_lines.lisp input.jsonl scores.jsonl"))))
