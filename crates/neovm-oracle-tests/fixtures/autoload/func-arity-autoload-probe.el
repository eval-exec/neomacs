;;; func-arity-autoload-probe.el --- func-arity autoload oracle fixture -*- lexical-binding: t; -*-

(defun neovm--func-arity-autoload-fn (a &optional b)
  "Autoloaded function fixture for `func-arity'."
  (list a b))

(defmacro neovm--func-arity-autoload-mac (x &rest xs)
  "Autoloaded macro fixture for `func-arity'."
  (cons 'list (cons x xs)))

(provide 'func-arity-autoload-probe)

;;; func-arity-autoload-probe.el ends here
