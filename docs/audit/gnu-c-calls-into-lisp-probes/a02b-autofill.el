(with-temp-buffer (setq-local auto-fill-function #'ignore) (fset 'internal-auto-fill (lambda () t)) (self-insert-command 1 ?\s) (print undo-auto--this-command-amalgamating))
