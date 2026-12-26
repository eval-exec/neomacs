;;; func-arity-autoload-macro-probe.el --- func-arity macro autoload oracle fixture -*- lexical-binding: t; -*-

(defmacro neovm--func-arity-autoload-mac (x &rest xs)
  "Autoloaded macro fixture for `func-arity'."
  (cons 'list (cons x xs)))

(provide 'func-arity-autoload-macro-probe)

;;; func-arity-autoload-macro-probe.el ends here
