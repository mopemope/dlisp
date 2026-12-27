(require "clojure")

;; The same transformation can run over an infinite source or a vector.
(defun readings ()
  (let ((xf (comp (filter positive?) (map inc) (take 3))))
    [(into [] xf (iterate inc -1)) (transduce xf + 0 [5 0 6 7 8])]))

(defprotocol Describe (describe [x]))
(extend-type :integer Describe (describe [x] (str "number " x)))
(extend-type :string Describe (describe [x] (string-upper x)))

(defmulti render :kind)
(defmethod render :sample [event] (describe (get event :value)))
(defmethod render :default [event] "unknown")

(print (readings))
(print (take 4 (map inc (iterate inc 0))))
(print (render {:kind :sample :value 42}))
(print (render {:kind :sample :value "ok"}))
(print (render {:kind :other}))
