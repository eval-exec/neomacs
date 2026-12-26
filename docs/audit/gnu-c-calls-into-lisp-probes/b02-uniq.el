(let (calls) (advice-add 'uniquify--rename-buffer-advice :before (lambda (&rest a) (push a calls))) (with-temp-buffer (rename-buffer "probe-u")) (print calls))
