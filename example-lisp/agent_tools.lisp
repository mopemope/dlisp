;; Keep equal scores in source order and sum the flattened batches.
(require "core")

(defun main ()
  (let* ((rows (mapcat identity [[{:score 3 :id :a} {:score 1 :id :b}]
                                [{:score 3 :id :c}]]))
         (ordered (sort-by (lambda (row) (get row :score)) rows))
         (scores (map (lambda (row) (get row :score)) ordered)))
    (print (map (lambda (row) (get row :id)) ordered))
    (print (apply + scores))
    (print (reduce-kv (lambda (sum i x) (+ sum (* i x))) 0 [1 2 3]))
    (try (throw {:code :missing :message "Missing field"})
         (catch e (print (get (error-data e) :code))))))
