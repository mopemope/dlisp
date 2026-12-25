(require "http")

(defun echo-messages (ws)
  (loop [message (websocket-read ws)]
    (unless (nil? message)
      (websocket-write ws message)
      (recur (websocket-read ws)))))

(defun echo-parts (ws)
  (loop [part (websocket-read-part ws)]
    (when part
      (websocket-write-part ws (nth part 0) (nth part 1) (nth part 2))
      (recur (websocket-read-part ws)))))

(defun body-size (stream)
  (loop [total 0]
    (let ((part (http-body-next stream)))
      (if (nil? part) total (recur (+ total (count part)))))))

(defun send-parts (out)
  (http-stream-write out "begin")
  (dotimes (i 1024) (http-stream-write out [0 255]))
  (http-stream-write out "end"))

(defun echo-options (request response)
  (websocket-protocol (websocket-deflate response) (websocket-select request ["echo.v2" "echo.v1"])))

(defun route (request)
  (let ((method (get request :method)) (target (get request :target)))
    (cond
      ((and (= method "GET") (= target "/stream")) (http-stream-response 200 send-parts))
      ((and (or (= method "GET") (= method "CONNECT")) (= target "/ws-stream"))
        (echo-options request (websocket-stream-response echo-parts)))
      ((and (or (= method "GET") (= method "CONNECT")) (= target "/ws")) (echo-options request (websocket-response echo-messages)))
      ((and (= method "POST") (= target "/size"))
        (http-response 200 (str (body-size (get request :body-stream)))))
      ((and (= method "GET") (= target "/")) (http-response 200 "こんにちは、dlisp!"))
      ((and (= method "GET") (= target "/chunks")) (http-chunked-response 200 ["こんにちは、" "dlisp!"]))
      ((and (= method "POST") (= target "/echo")) (http-response 200 (get request :body)))
      (true (http-response 404 "Not Found")))))

(defun open-listener (args)
  (cond
    ((empty? args) (tcp-listen "127.0.0.1:8080"))
    ((= (count args) 1) (tcp-listen (car args)))
    ((and (= (count args) 4) (= (car args) "--dual"))
      (https-listen (nth args 1) (nth args 2) (nth args 3)))
    ((and (= (count args) 5) (= (car args) "--dual"))
      (https-listen (nth args 1) (nth args 2) (nth args 3) (nth args 4)))
    ((and (= (count args) 4) (= (car args) "--http3"))
      (http3-listen (nth args 1) (nth args 2) (nth args 3)))
    ((and (= (count args) 5) (= (car args) "--http3"))
      (http3-listen (nth args 1) (nth args 2) (nth args 3) (nth args 4)))
    ((= (count args) 3) (tls-listen (nth args 0) (nth args 1) (nth args 2)))
    ((= (count args) 4) (tls-listen (nth args 0) (nth args 1) (nth args 2) (nth args 3)))
    (true (throw "usage: http_server [--http3|--dual] [address [cert.pem key.pem [client-ca.pem]]]"))))

(defun main ()
  (let ((listener (open-listener (script-args))))
    (http-shutdown listener "signals")
    (print (tcp-local-addr listener))
    (http-serve-stream listener "/size" route)))
