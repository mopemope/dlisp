(require "cluster")

(defun main ()
  (let* ((directory (nth (script-args) 0))
         (endpoint (nth (script-args) 1))
         (lease (rpc-call directory 1 "service.register"
                   (hash-map "name" "echo" "url" endpoint "ttl-ms" 30000) {}))
         (urls (rpc-call directory 2 "service.discover" {"name" "echo"} {})))
    ;; Never send data to another registrant's URL.
    (unless (contains? (set urls) endpoint) (throw :registration-missing))
    (print (rpc-call endpoint "call" "echo" [42] {}))
    (print (rpc-call directory 3 "service.remove" (hash-map "lease" lease) {}))))
