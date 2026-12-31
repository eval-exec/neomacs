//! Oracle parity tests for GNU `lookup-image-map` and the hot spots it
//! searches (`find_hot_spot` and `on_hot_spot_p`, `src/xdisp.c`).

#[test]
fn oracle_prop_lookup_image_map_finds_rectangles_circles_and_polygons() {
    // One letter for each pixel of a grid: a rectangle includes both corners,
    // a circle its rim, and a polygon only some of the pixels on its edges.
    let form = r#"(let ((map '(((rect . ((2 . 1) . (6 . 4))) r (help-echo "a"))
                 ((circle . ((14 . 4) . 3)) c)
                 ((circle . ((14 . 4) . 4.5)) o)
                 ((poly . [1 8 9 6 16 10 9 18 5 12]) p)
                 ((rect . ((0 . 6) . (20 . 7))) s))))
      (mapcar (lambda (y)
                (mapconcat (lambda (x)
                             (let ((entry (lookup-image-map map x y)))
                               (if entry (symbol-name (cadr entry)) ".")))
                           (number-sequence -1 20) ""))
              (number-sequence -1 19)))"#;
    let expect = expect_test::expect![[
        r#""OK (\"......................\" \".............ooooo....\" \"...rrrrr....ooocooo...\" \"...rrrrr...oocccccoo..\" \"...rrrrr...oocccccoo..\" \"...rrrrr...occccccco..\" \"...........oocccccoo..\" \".ssssssppppoocccccooss\" \".sspppppppppooocooosss\" \"...ppppppppppooooo....\" \"....pppppppppppp......\" \".....pppppppppppp.....\" \"......ppppppppppp.....\" \".......ppppppppp......\" \"........ppppppp.......\" \"........pppppp........\" \".........pppp.........\" \"..........pp..........\" \"..........p...........\" \"......................\" \"......................\")""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_lookup_image_map_skips_malformed_entries_and_returns_the_entry() {
    let form = r#"(let* ((good '((rect . ((0 . 0) . (9 . 9))) id (pointer hand)))
            (map (list nil 'x '(x) '((rect)) '((rect . 1) a) '((rect . ((0 . 0))) a)
                       '((rect . ((0.0 . 0) . (9 . 9))) a) '((circle . ((0 . 0) . r)) a)
                       '((circle . ((0 . 0.5) . 9)) a) '((poly . (0 0 9 0 9 9)) a)
                       '((poly . [0 0 9 0 9]) a) '((poly . [0 0 9 9]) a)
                       '((poly . [0 0 9 0 9 9 0 x]) a) '((oval . ((0 . 0) . 9)) a)
                       '(((rect) . ((0 . 0) . (9 . 9))) a) good)))
      (list (eq good (lookup-image-map map 3 3))
            (lookup-image-map map 10 3)
            (lookup-image-map (cons (car (last map)) 'tail) 0 0)
            (lookup-image-map '(((rect . ((0 . 0) . (9 . 9)))) . tail) 9 9)
            (lookup-image-map 'map 1 2)
            (lookup-image-map nil 'x "y")
            (lookup-image-map '(((circle . ((0 . 0) . -5)) c)) 3 4)
            (lookup-image-map `(((rect . ((0 . 0) . (,most-positive-fixnum . 9))) big))
                              most-positive-fixnum 1)
            (condition-case e (lookup-image-map map 1.0 1) (error e))
            (condition-case e (lookup-image-map map 1 nil) (error e))))"#;
    let expect = expect_test::expect![[
        r#""OK (t nil ((rect (0 . 0) 9 . 9) id (pointer hand)) ((rect (0 . 0) 9 . 9)) nil nil ((circle (0 . 0) . -5) c) ((rect (0 . 0) 0 . 9) big) (wrong-type-argument fixnump 1.0) (wrong-type-argument fixnump nil))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
