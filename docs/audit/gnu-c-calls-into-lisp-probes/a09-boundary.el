(progn (fset 'undo-auto--add-boundary (lambda () (error "boom"))) (execute-kbd-macro "a") (message "survived %S" (buffer-string)))
