;; Print a line per order with a known price, then the order count and total.
(require "core")

(defun main ()
  (let* ((orders [{:id "A" :prices [120 nil 80] :discount 10}
                  {:id "B" :prices [nil]}
                  {:id "C" :prices [50 0]}])
         (priced? (complement nil?))
         (rows (for [order orders
                     :let [prices (filter priced? (get order :prices))
                           discount (get order :discount)]
                     :when (not-empty prices)]
                 [(get order :id) (cond-> (sum prices) discount (- discount))]))
         (amount (lambda (row) (nth row 1))))
    (doseq [[id total] rows]
      (println id total))
    (print ((juxt count sum) (map amount rows)))))
