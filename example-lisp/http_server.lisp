(require "http")

(defun route (request)
  (let ((method (get request :method)) (target (get request :target)))
    (cond
      ((and (= method "GET") (= target "/")) (http-response 200 "こんにちは、dlisp!"))
      ((and (= method "GET") (= target "/chunks")) (http-chunked-response 200 ["こんにちは、" "dlisp!"]))
      ((and (= method "POST") (= target "/echo")) (http-response 200 (get request :body)))
      (true (http-response 404 "Not Found")))))

(defun open-listener (args)
  (cond
    ((empty? args) (tcp-listen "127.0.0.1:8080"))
    ((= (count args) 1) (tcp-listen (car args)))
    ((= (count args) 3) (tls-listen (nth args 0) (nth args 1) (nth args 2)))
    ((= (count args) 4) (tls-listen (nth args 0) (nth args 1) (nth args 2) (nth args 3)))
    (true (throw "usage: http_server [address [cert.pem key.pem [client-ca.pem]]]"))))

(defun main ()
  (let ((listener (open-listener (script-args))))
    (print (tcp-local-addr listener))
    (http-serve listener route)))
