;;; func-arity-autoload-probe.el --- func-arity autoload oracle fixture -*- lexical-binding: t; -*-

(defun neovm--func-arity-autoload-fn (a &optional b)
  "Autoloaded function fixture for `func-arity'."
  (list a b))

(provide 'func-arity-autoload-probe)

;;; func-arity-autoload-probe.el ends here
