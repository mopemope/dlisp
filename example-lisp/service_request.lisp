(require "http")

;; Run a server with (for example) example-lisp/http_server.lisp, then pass
;; http://127.0.0.1:8080/echo as the first argument to this script.
(defun main ()
  (let ((args (script-args)))
    (when (empty? args) (throw "expected an HTTP echo URL"))
    (let* ((job (task-timeout 3000 http-post-json (first args)
                   {"item" "猫" "qty" 3} {:timeout-ms 2500}))
           (reply (await job)))
      (print (get reply :status))
      (print (get (http-read-json reply) "item")))))
