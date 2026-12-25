;; One GET per connection. Optional argument: 127.0.0.1:PORT
(defun respond (client status body)
  (tcp-write-line client (str "HTTP/1.1 " status))
  (tcp-write-line client "Content-Type: text/plain; charset=utf-8")
  (tcp-write-line client (str "Content-Length: " (string-byte-length body)))
  (tcp-write-line client "Connection: close")
  (tcp-write-line client "")
  (tcp-write client body))

(defun headers-complete (client)
  (loop [remaining 64 host false]
    (let ((line (tcp-read-line client)))
      (if (nil? line) false
        (if (= line "") host
          (if (and (> remaining 0) (string-contains? line ":"))
              (if (string-starts-with? (string-lower line) "host:")
                  (if (or host (= (string-trim (substring line 5 (string-length line))) ""))
                      false
                      (recur (- remaining 1) true))
                  (recur (- remaining 1) host))
              false))))))

(defun handle-request (client)
  (let ((request (tcp-read-line client)))
    (when request
      (if (and (string-starts-with? request "GET /")
               (string-ends-with? request " HTTP/1.1")
               (= (count (string-split request " ")) 3)
               (headers-complete client))
          (if (= request "GET / HTTP/1.1")
              (respond client "200 OK" "こんにちは、dlisp!")
              (respond client "404 Not Found" "Not Found"))
          (respond client "400 Bad Request" "Bad Request")))))

(defun serve-one (listener)
  (let ((client (tcp-accept listener)))
    (try (handle-request client) (catch e nil))
    (tcp-close client)))

(defun main ()
  (let ((listener (tcp-listen (if (empty? (script-args)) "127.0.0.1:8080" (car (script-args))))))
    (print (tcp-local-addr listener))
    (loop [n 0]
      (serve-one listener)
      (recur 0))))
