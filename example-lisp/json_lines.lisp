;; Turn a manifest of relative filenames and labels into JSON Lines on stdout.
(require "core")

(defun manifest-row (line)
  (let ((pair (string-split-once line "=")))
    (if pair
        (let ((path (first pair)))
          [(path-stem path) (path-extension path) (second pair)])
        (throw (str "Missing = in " line)))))

(defun main ()
  (let* ((source (first (script-args)))
         (lines (if source
                    (or (read-lines source) (throw (str "Missing file " source)))
                    ["data/report.csv=run=42" "notes=todo"]))
         (rows (map manifest-row lines)))
    (print-str (json-lines-stringify rows))))
