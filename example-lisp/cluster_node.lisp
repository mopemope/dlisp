;; Local demo only. Registry writes require a trusted network.
(require "cluster")

(defun main ()
  (let* ((listener (tcp-listen (car (script-args))))
         (store (metrics))
         (methods (assoc (discovery-methods (service-registry)) "echo"
                    (lambda (params)
                      (counter-add! store "echo_total" 1)
                      (log-json "info" "echo" {})
                      params))))
    (http-shutdown listener "signals")
    (print (tcp-local-addr listener))
    (http-serve listener (cluster-handler methods (lambda () true) (lambda () true) store))))
