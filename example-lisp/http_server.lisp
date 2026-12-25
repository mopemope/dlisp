(require "http")

(defun route (request)
  (let ((method (get request :method)) (target (get request :target)))
    (cond
      ((and (= method "GET") (= target "/")) (http-response 200 "こんにちは、dlisp!"))
      ((and (= method "POST") (= target "/echo")) (http-response 200 (get request :body)))
      (true (http-response 404 "Not Found")))))

(defun main ()
  (let ((listener (tcp-listen (if (empty? (script-args)) "127.0.0.1:8080" (car (script-args))))))
    (print (tcp-local-addr listener))
    (http-serve listener route)))
