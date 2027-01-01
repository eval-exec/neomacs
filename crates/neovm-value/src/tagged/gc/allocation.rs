//! Allocation: every `alloc_*` entry point of the GC-managed heap (conses, strings, floats, vectors, char-tables, hash tables, obarrays, lambdas, macros, records).
//!
//! Moved out of `gc.rs` unchanged; a child module so it keeps the
//! parent's view of its private items (`use super::*`).

use super::*;

impl TaggedHeap {
    /// Allocate a cons cell. Returns a tagged Value.
    ///
    /// GNU `Fcons` (`src/alloc.c:2599`): take a cell, store car and cdr.
    /// The cell comes from the open allocation region (`alloc_region.rs`),
    /// which was charged to the consing counters and, when the heap
    /// allocates black, pre-marked when it was granted — so there is
    /// nothing per cons to count or mark. Like `Fcons`, this MUST NOT
    /// collect or run Lisp: the list builders below and the JIT shims
    /// (`neovm_jit_cons`, `neovm_jit_list`) hold an unrooted accumulator
    /// across it, exactly as GNU's C locals do.
    #[inline(always)]
    pub fn alloc_cons(&mut self, car: TaggedValue, cdr: TaggedValue) -> TaggedValue {
        let cell = self.take_cons_cell();
        // SAFETY: `cell` is a live, cell-aligned, unpublished slot of a block
        // this heap owns, reserved for this allocation by the open region.
        let slot = unsafe { crate::tagged::cons_cell::FreshConsSlot::from_raw(cell) };
        ConsCell::init_fresh_release(slot, car, cdr)
    }

    /// Whether a new object must be born marked: a cons born while a block
    /// is unswept must survive that block's reclaim, and one born during a
    /// concurrent mark must survive this cycle's sweep (the GC thread won't
    /// reach it, and a black owner may point at it before the next root
    /// snapshot). A property of the allocation region, decided at its grant.
    #[inline(always)]
    pub(super) fn allocates_black(&self) -> bool {
        self.sweep_in_progress || self.concurrent_mark_running()
    }

    /// GNU `Flist` (`src/alloc.c:2699`): `val = Qnil; while (nargs > 0) val =
    /// Fcons (args[--nargs], val);`.
    ///
    /// The accumulator crosses only `take_cons_cell`, which cannot collect or
    /// run Lisp, so it needs no root — GNU's `Flist` roots nothing either.
    /// VALUES stay the caller's responsibility (they are its operand-stack
    /// span, its subr arguments, or its own locals), exactly as for
    /// `alloc_cons`'s `car`.
    #[inline]
    pub fn list_from_slice(&mut self, values: &[TaggedValue]) -> TaggedValue {
        let mut acc = TaggedValue::NIL;
        for &value in values.iter().rev() {
            let cell = self.take_cons_cell();
            // SAFETY: as in `alloc_cons`: an owned unpublished cell the region
            // reserved, fully initialized before it is published.
            let slot = unsafe { crate::tagged::cons_cell::FreshConsSlot::from_raw(cell) };
            acc = ConsCell::init_fresh_release(slot, value, acc);
        }
        acc
    }

    /// Allocate a string object from the STRING ARENA PAGES.
    ///
    /// Every slot allocation/reuse performs a FULL-header `ptr::write` of the
    /// whole 56-byte `StringObj` — a fresh `GcHeader` (kind=String,
    /// tenured=false, next=null) plus the moved-in `LispString`, whose
    /// `intervals` `AtomicPtr` word overwrites any STALE interval pointer
    /// left by the slot's previous occupant BEFORE the value is published
    /// (for a fresh `LispString` that word is null; a leaked stale non-null
    /// word would be taken for a live table by the GC thread's null-check
    /// and dereferenced by `mark_value`'s interval trace — a UAF). Writing
    /// the atomic word non-atomically inside `ptr::write` is sound: the slot
    /// is unreachable by any other thread until the tagged value escapes.
    /// Then the same unconditional born-at-parity store `link_object`
    /// applies.
    ///
    /// Page strings are OWNED via the page-span oracle: they NEVER touch
    /// `all_objects`, `non_cons_object_addrs`, or `link_object` — the
    /// intrusive lists sweep with `free_gc_object`/`Box::from_raw`, which
    /// would corrupt the heap on a page pointer. The page sweep is the only
    /// string reclaimer (it `drop_in_place`s dead slots, freeing the byte
    /// storage and interval table the string owns).
    pub fn alloc_string(&mut self, s: crate::heap_types::LispString) -> TaggedValue {
        let empty_kind = (s.sbytes() == 0).then(|| s.storage_kind());
        if let Some(value) = empty_kind.and_then(|kind| self.canonical_empty_strings.get(kind)) {
            return value;
        }

        self.add_memory_use_count(MemoryUseCountSlot::Strings, 1);
        self.add_memory_use_count(MemoryUseCountSlot::StringChars, s.sbytes() as u64);
        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.string_arena.alloc_slot() };
        unsafe {
            // FULL-HEADER WRITE: never partially reuse prior slot bytes.
            std::ptr::write(
                ptr,
                StringObj {
                    header: GcHeader::new(HeapObjectKind::String),
                    data: s,
                },
            );
            // BORN-AT-PARITY, unconditionally — the link seam's store (see
            // `link_object`): allocate-black during a mark/sweep, pre-armed
            // white for the next `begin_collection` flip otherwise.
            (*ptr).header.set_marked(self.mark_parity);
        }
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::string_allocation_bytes(&*ptr) });
        let value = unsafe { TaggedValue::from_string_ptr(ptr) };
        if let Some(kind) = empty_kind {
            self.canonical_empty_strings.install_owned(kind, value)
        } else {
            value
        }
    }

    /// Allocate a float object from the FLOAT ARENA PAGES.
    ///
    /// The slot comes from the open float allocation region
    /// (`alloc_region.rs`), whose slots were reserved (alloc bits set),
    /// charged to the consing counters and FULL-HEADER-WRITTEN when the
    /// region was granted — a fresh `GcHeader` (kind=Float, tenured=false,
    /// remembered=false, next=null) born at the heap's current mark parity,
    /// exactly the header a float used to get at hand-out. A reused slot's
    /// stale bytes never leak into the new object: a stale mark bit is a
    /// same-cycle-reuse UAF, a stale kind a type-confused free, a stale
    /// tenured flag a leak plus child-UAF (never traced, never swept). The
    /// region closes before every parity flip, so the parity it wrote is
    /// the current one. Only the value is written here.
    ///
    /// Page floats are OWNED via the page-span oracle (stage-3 fold-in: they
    /// no longer touch `non_cons_object_addrs` — `mark_value`'s
    /// owned-vs-mapped routing and `is_heap_young` answer through
    /// `float_arena.owns`) and are NOT `link_object`ed — the intrusive lists
    /// sweep with `free_gc_object`/`Box::from_raw`, which would corrupt the
    /// heap on a page pointer. The page sweep is the only float reclaimer.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_float(&mut self, value: f64) -> TaggedValue {
        self.alloc_float_inline(value)
    }

    /// [`Self::alloc_float`] inlined into its caller: for the JIT's float
    /// boxing shim, which makes nearly every float a float loop allocates.
    /// Other callers keep the call, so the VM's arithmetic arms stay small.
    #[inline(always)]
    #[doc(hidden)]
    pub fn alloc_float_inline(&mut self, value: f64) -> TaggedValue {
        let ptr = self.take_float_slot();
        // SAFETY: a reserved slot of an owned float page whose header the
        // region wrote; only the value is left.
        unsafe { std::ptr::addr_of_mut!((*ptr).value).write(value) };
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        unsafe { TaggedValue::from_float_ptr(ptr) }
    }

    /// Allocate a vector from the VECTOR ARENA PAGES.
    ///
    /// This is the single `VecLikeType::Vector` allocation chokepoint (every
    /// other veclike stays a `Box` through `link_veclike`). One FULL-header
    /// `ptr::write` of the whole 48-byte `VectorObj` (fresh `VecLikeHeader`
    /// plus the `LispValueVec` built from `items` — a reused slot's stale
    /// bytes never leak), then the unconditional born-at-parity store.
    ///
    /// INCREMENTAL VECTOR REGISTRY (Fix A) at the page chokepoint: page
    /// vectors never pass `link_veclike`, so the registry insert lives HERE
    /// and the matching remove lives in the page sweep's free hook
    /// (`sweep_arena_pages_ranges`) — the Tier-B vecsnap keeps enumerating
    /// every live vector. Page vectors never touch `all_objects` /
    /// `non_cons_object_addrs`; the page sweep is their only reclaimer (its
    /// `drop_in_place` frees the element `Vec` the vector owns).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_vector(&mut self, items: Vec<TaggedValue>) -> TaggedValue {
        let ptr = self.alloc_vector_raw(items);
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a vector slot from the vector arena pages and return its typed
    /// raw pointer without an integer-to-pointer round-trip. Used by
    /// `alloc_vector` and by strict-provenance Miri tests.
    pub(crate) fn alloc_vector_raw(&mut self, items: Vec<TaggedValue>) -> *mut VectorObj {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, items.len() as u64);
        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.vector_arena.alloc_slot() };
        unsafe {
            // FULL-HEADER WRITE: never partially reuse prior slot bytes.
            std::ptr::write(
                ptr,
                VectorObj {
                    header: VecLikeHeader::new(VecLikeType::Vector),
                    data: items.into(),
                },
            );
            // BORN-AT-PARITY, unconditionally — the link seam's store (see
            // `link_veclike`).
            (*ptr).header.gc.set_marked(self.mark_parity);
        }
        let registered = self.vector_object_addrs.insert(ptr as usize);
        debug_assert!(
            registered,
            "page vector allocated twice (bitmap/registry out of sync)"
        );
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(
            size_of::<VectorObj>()
                .saturating_add(Self::lisp_value_vec_storage_bytes(unsafe { &(*ptr).data })),
        );
        ptr
    }

    /// Number of live 64 KiB pages currently owned by `vector_arena`.
    #[cfg(test)]
    pub(crate) fn vector_arena_page_count(&self) -> usize {
        self.vector_arena.pages.len()
    }

    /// Allocate a GNU-shaped char-table.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_char_table(
        &mut self,
        purpose: TaggedValue,
        init: TaggedValue,
        n_extras: usize,
    ) -> TaggedValue {
        self.alloc_char_table_with_extras(purpose, init, vec![init; n_extras])
    }

    /// Use already-reserved extra slots from the validated Lisp boundary.
    pub(crate) fn alloc_char_table_with_extras(
        &mut self,
        purpose: TaggedValue,
        init: TaggedValue,
        extras: Vec<TaggedValue>,
    ) -> TaggedValue {
        let n_extras = extras.len();
        let contents = [init; CHAR_TABLE_TOP_SLOTS].map(AtomicTaggedValue::new);
        self.add_memory_use_count(
            MemoryUseCountSlot::VectorCells,
            (4 + CHAR_TABLE_TOP_SLOTS + n_extras) as u64,
        );
        let obj = Box::new(CharTableObj {
            header: VecLikeHeader::new(VecLikeType::CharTable),
            defalt: init.into(),
            parent: TaggedValue::NIL.into(),
            purpose: purpose.into(),
            ascii: init.into(),
            contents,
            extras: extras.into(),
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe {
            size_of::<CharTableObj>()
                .saturating_add(Self::lisp_value_vec_storage_bytes(&(*ptr).extras))
        });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a GNU-shaped sub-char-table.
    pub(crate) fn alloc_sub_char_table(
        &mut self,
        depth: i32,
        min_char: i32,
        contents: Vec<TaggedValue>,
    ) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, contents.len() as u64);
        let obj = Box::new(SubCharTableObj {
            header: VecLikeHeader::new(VecLikeType::SubCharTable),
            depth,
            min_char,
            contents: contents.into(),
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe {
            size_of::<SubCharTableObj>()
                .saturating_add(Self::lisp_value_vec_storage_bytes(&(*ptr).contents))
        });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a hash table.
    pub fn alloc_hash_table(&mut self, table: crate::value::LispHashTable) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, 1);
        let obj = Box::new(HashTableObj::new(table));
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::hash_table_object_bytes(&*ptr) });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a GNU-shaped obarray object.
    pub(crate) fn alloc_obarray(&mut self, buckets: Vec<TaggedValue>) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, buckets.len() as u64);
        let obj = Box::new(ObarrayObj {
            header: VecLikeHeader::new(VecLikeType::Obarray),
            buckets: buckets.into(),
            count: 0,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::obarray_object_bytes(&*ptr) });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a lambda.
    /// Allocate a lambda (interpreted closure) as a Value vector.
    /// Matches GNU Emacs's PVEC_CLOSURE: all slots are GC-traced Values.
    ///
    /// Allocated from the LAMBDA ARENA PAGES (task 03/3b): one FULL-header
    /// `ptr::write` of the whole `LambdaObj` (a reused slot's stale bytes
    /// never leak — a stale kind would type-confuse the Drop of garbage
    /// `Vec`/`OnceLock` pointers), then the unconditional born-at-parity
    /// store. Page lambdas are OWNED via the page-span oracle
    /// (`lambda_arena.owns`, routed by `owns_veclike_object`): they NEVER
    /// touch `all_objects` / `non_cons_object_addrs` / `link_veclike` — the
    /// intrusive lists sweep with `free_gc_object`/`Box::from_raw`, which
    /// would corrupt the heap on a page pointer. The page sweep is the only
    /// lambda reclaimer (its `drop_in_place` frees the closure slot `Vec` +
    /// the cached `LambdaParams`). MARKING IS UNCHANGED — the GC thread still
    /// defers every lambda to the STW termination drain (concurrent claiming
    /// is a future task); `mark_value`'s owned veclike arm traces it as before.
    pub fn alloc_lambda(&mut self, slots: Vec<TaggedValue>) -> TaggedValue {
        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.lambda_arena.alloc_slot() };
        unsafe {
            // FULL-HEADER WRITE: never partially reuse prior slot bytes.
            std::ptr::write(
                ptr,
                LambdaObj {
                    header: VecLikeHeader::new(VecLikeType::Lambda),
                    data: slots.into(),
                    parsed_params: std::sync::OnceLock::new(),
                },
            );
            // BORN-AT-PARITY, unconditionally — the link seam's store.
            (*ptr).header.gc.set_marked(self.mark_parity);
        }
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::lambda_object_bytes(&*ptr) });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a lambda from a LambdaData (bridge for migration).
    /// Converts LambdaData fields to the Value vector layout.
    pub(crate) fn alloc_lambda_from_data(&mut self, data: crate::value::LambdaData) -> TaggedValue {
        let slots = data.to_closure_slots();
        self.alloc_lambda(slots)
    }

    /// Allocate a macro as a Value vector, from the MACRO ARENA PAGES (task
    /// 03/3b — same discipline as `alloc_lambda`, own arena at the shared
    /// 128B stride; `drop_in_place` frees the slot `Vec` + cached params).
    pub fn alloc_macro(&mut self, slots: Vec<TaggedValue>) -> TaggedValue {
        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.macro_arena.alloc_slot() };
        unsafe {
            // FULL-HEADER WRITE: never partially reuse prior slot bytes.
            std::ptr::write(
                ptr,
                MacroObj {
                    header: VecLikeHeader::new(VecLikeType::Macro),
                    data: slots.into(),
                    parsed_params: std::sync::OnceLock::new(),
                },
            );
            // BORN-AT-PARITY, unconditionally.
            (*ptr).header.gc.set_marked(self.mark_parity);
        }
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::macro_object_bytes(&*ptr) });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a macro from a LambdaData (bridge for migration).
    pub(crate) fn alloc_macro_from_data(&mut self, data: crate::value::LambdaData) -> TaggedValue {
        let slots = data.to_closure_slots();
        self.alloc_macro(slots)
    }

    /// Allocate a buffer reference.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_buffer(&mut self, id: crate::value::buffer_vocab::BufferId) -> TaggedValue {
        let obj = Box::new(BufferObj {
            header: VecLikeHeader::new(VecLikeType::Buffer),
            id,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<BufferObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a window reference.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_window(&mut self, id: u64) -> TaggedValue {
        let obj = Box::new(WindowObj {
            header: VecLikeHeader::new(VecLikeType::Window),
            id,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<WindowObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a frame reference.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_frame(&mut self, id: u64) -> TaggedValue {
        let obj = Box::new(FrameObj {
            header: VecLikeHeader::new(VecLikeType::Frame),
            id,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<FrameObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a timer reference.
    pub(crate) fn alloc_timer(&mut self, id: u64) -> TaggedValue {
        let obj = Box::new(TimerObj {
            header: VecLikeHeader::new(VecLikeType::Timer),
            id,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<TimerObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a process reference.
    pub(crate) fn alloc_process(&mut self, id: crate::heap_types::ProcessId) -> TaggedValue {
        let obj = Box::new(ProcessObj {
            header: VecLikeHeader::new(VecLikeType::Process),
            id,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<ProcessObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a display terminal object.
    pub(crate) fn alloc_terminal(&mut self, id: u64) -> TaggedValue {
        let obj = Box::new(TerminalObj {
            header: VecLikeHeader::new(VecLikeType::Terminal),
            id,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<TerminalObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate an xwidget model object.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_xwidget(
        &mut self,
        type_: TaggedValue,
        title: TaggedValue,
        buffer: TaggedValue,
        width: i32,
        height: i32,
        xwidget_id: u32,
        webview_id: neovm_display_identity::WebViewId,
    ) -> TaggedValue {
        let obj = Box::new(XwidgetObj {
            header: VecLikeHeader::new(VecLikeType::Xwidget),
            plist: TaggedValue::NIL,
            type_,
            buffer,
            title,
            script_callbacks: TaggedValue::NIL,
            height,
            width,
            xwidget_id,
            webview_id,
            kill_without_query: false,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<XwidgetObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a packed bool-vector (`BoolVectorObj`) of `nbits` bits from
    /// `words` (exactly `⌈nbits/64⌉` of them; bits past `nbits` are cleared)
    /// out of the BOOL-VECTOR ARENA PAGES (64-byte slots, 128-bit inline storage).
    ///
    /// Page bool-vectors are owned via the page-span oracle (routed by
    /// `owns_veclike_object`) and are NOT `link_veclike`d: no intrusive-list
    /// node and no `non_cons_object_addrs` insert. Bool-vectors of at most 128
    /// bits store their words inline with zero secondary heap allocation;
    /// larger bool-vectors spill a `Box<[u64]>` that the page sweep's
    /// `drop_in_place` frees.
    ///
    /// `memory-use-counts` vector-cells grows by `1 + ⌈nbits/64⌉`, as GNU's
    /// `make_clear_bool_vector` counts it (the `size` word plus the data
    /// words; the header is not a cell).
    pub(crate) fn alloc_bool_vector(&mut self, nbits: usize, words: Vec<u64>) -> TaggedValue {
        let nwords = words.len();
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, 1 + nwords as u64);
        let obj = BoolVectorObj::new_with_header(
            VecLikeHeader::with_gc(
                GcHeader::new_marked(HeapObjectKind::VecLike, self.mark_parity),
                VecLikeType::BoolVector,
            ),
            nbits,
            words,
        );
        self.alloc_bool_vector_obj(obj)
    }

    /// Allocate a packed bool-vector directly from a borrowed word slice
    /// without constructing a temporary `Vec<u64>` when `nbits <= 128`.
    #[inline]
    pub(crate) fn alloc_bool_vector_from_slice(
        &mut self,
        nbits: usize,
        words: &[u64],
    ) -> TaggedValue {
        let nwords = words.len();
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, 1 + nwords as u64);
        let obj = BoolVectorObj::from_slice_with_header(
            VecLikeHeader::with_gc(
                GcHeader::new_marked(HeapObjectKind::VecLike, self.mark_parity),
                VecLikeType::BoolVector,
            ),
            nbits,
            words,
        );
        self.alloc_bool_vector_obj(obj)
    }

    #[inline(always)]
    fn alloc_bool_vector_obj(&mut self, obj: BoolVectorObj) -> TaggedValue {
        let spill_bytes = obj.spill_bytes();
        // SAFETY: `alloc_slot()` returns a unique, aligned uninitialized slot
        // inside `self.bool_vector_arena`; `ptr::write` initializes the header
        // and payload immediately without dropping uninitialized slot bytes.
        let ptr = unsafe { self.bool_vector_arena.alloc_slot() };
        unsafe { std::ptr::write(ptr, obj) };
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<BoolVectorObj>().saturating_add(spill_bytes));
        // SAFETY: `ptr` points to a live, initialized `BoolVectorObj` whose
        // first field (`#[repr(C)]`) is `VecLikeHeader`.
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a GC-managed shader-surface handle.
    ///
    /// Deliberately NOT registry-rooted (contrast `alloc_finalizer` /
    /// xwidgets' `internal_xwidget_list`): the handle dies when Lisp drops
    /// it, and `free_gc_object` then queues `surface_id` on
    /// `pending_surface_destroys` for the evaluator's post-collection drain.
    pub(crate) fn alloc_surface_handle(&mut self, surface_id: u32) -> TaggedValue {
        let obj = Box::new(SurfaceObj {
            header: VecLikeHeader::new(VecLikeType::SurfaceHandle),
            surface_id,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<SurfaceObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Move a fully initialized thread payload onto the existing Thread tag.
    /// Allocation cannot collect; the caller roots the returned identity before
    /// its next safe point. Linking publishes the complete child schema.
    #[doc(hidden)]
    pub fn alloc_thread(
        &mut self,
        payload: crate::heap_types::threading::ThreadPayload,
    ) -> TaggedValue {
        let object = Box::new(ThreadObj::new(payload));
        let bytes = object.owned_bytes();
        let ptr = Box::into_raw(object);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr.cast()) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(bytes);
        // SAFETY: the linked, fully initialized ThreadObj owns this header.
        unsafe { TaggedValue::from_veclike_ptr(ptr.cast()) }
    }

    /// Allocate a mutex with its owned state and name storage charged together.
    #[doc(hidden)]
    pub fn alloc_mutex(
        &mut self,
        payload: crate::heap_types::threading::MutexPayload,
    ) -> TaggedValue {
        let object = Box::new(MutexObj::new(payload));
        let bytes = object.owned_bytes();
        let ptr = Box::into_raw(object);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr.cast()) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(bytes);
        // SAFETY: the linked, fully initialized MutexObj owns this header.
        unsafe { TaggedValue::from_veclike_ptr(ptr.cast()) }
    }

    /// Allocate a condition variable, including its strong mutex child.
    #[doc(hidden)]
    pub fn alloc_condvar(
        &mut self,
        payload: crate::heap_types::threading::CondVarPayload,
    ) -> TaggedValue {
        let object = Box::new(CondVarObj::new(payload));
        let bytes = object.owned_bytes();
        let ptr = Box::into_raw(object);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr.cast()) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(bytes);
        // SAFETY: the linked, fully initialized CondVarObj owns this header.
        unsafe { TaggedValue::from_veclike_ptr(ptr.cast()) }
    }

    /// Allocate a GC-managed video-session handle.
    pub(crate) fn alloc_video_handle(
        &mut self,
        video_id: neovm_display_identity::VideoId,
    ) -> TaggedValue {
        let obj = Box::new(VideoObj {
            header: VecLikeHeader::new(VecLikeType::VideoHandle),
            video_id,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<VideoObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Take the surface ids of handles the sweep reclaimed since the last
    /// drain. The evaluator's cycle-completed block queues a best-effort
    /// `DisplayHost::destroy_shader_surface` for each.
    pub fn take_pending_surface_destroys(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.pending_surface_destroys)
    }

    /// Take video ids whose last Lisp handle was reclaimed by the sweep.
    pub fn take_pending_video_destroys(&mut self) -> Vec<neovm_display_identity::VideoId> {
        std::mem::take(&mut self.pending_video_destroys)
    }

    /// Take tree-sitter parser, node, and compiled-query registry IDs whose
    /// Lisp objects were reclaimed by the sweep.
    pub fn take_pending_treesit_destroys(&mut self) -> super::PendingTreesitDestroys {
        std::mem::take(&mut self.pending_treesit_destroys)
    }

    /// Allocate an xwidget view object.
    pub fn alloc_xwidget_view(&mut self, model: TaggedValue, window: TaggedValue) -> TaggedValue {
        let obj = Box::new(XwidgetViewObj {
            header: VecLikeHeader::new(VecLikeType::XwidgetView),
            model,
            window,
            x: 0,
            y: 0,
            clip_right: 0,
            clip_bottom: 0,
            clip_top: 0,
            clip_left: 0,
            redisplayed: false,
            hidden: false,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<XwidgetViewObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a bytecode function from the BYTECODE ARENA PAGES.
    ///
    /// This is the single `VecLikeType::ByteCode` allocation chokepoint —
    /// every producer (`Value::make_bytecode`, the pdump restore placeholder
    /// at `DumpHeapObject::ByteCode`) funnels here. One FULL-header
    /// `ptr::write` of the whole `ByteCodeObj` (fresh `VecLikeHeader` plus
    /// the moved-in `ByteCodeFunction` — a reused slot's stale bytes never
    /// leak: a stale kind is a type-confused Drop of garbage `Vec` pointers),
    /// then the unconditional born-at-parity store (the `link_veclike` seam's
    /// store).
    ///
    /// Page bytecode is OWNED via the page-span oracle
    /// (`bytecode_arena.owns`, routed by `owns_veclike_object`): it NEVER
    /// touches `all_objects` / `non_cons_object_addrs` / `link_veclike` — the
    /// intrusive lists sweep with `free_gc_object`/`Box::from_raw`, which
    /// would corrupt the heap on a page pointer. The page sweep is the only
    /// bytecode reclaimer (its `drop_in_place` frees the ops/constants
    /// vectors, params, GNU byte maps, and docstring the function owns).
    ///
    /// MARKING (task 01 bytecode arm): the GC thread CLAIMS page bytecode
    /// discovered during a concurrent mark (page-base snapshot hit +
    /// `mark_claim_at`) and gray-pushes its children right there — sound
    /// because published bytecode is immutable (compile-time enforced; see
    /// the claim arm in `concurrent_try_mark_owned`). Snapshot misses
    /// (mid-cycle pages, mapped/dump residue) still defer to the STW
    /// termination drain, where `mark_value`'s owned veclike arm traces
    /// them exactly as before.
    #[inline(never)]
    pub fn alloc_bytecode(
        &mut self,
        data: crate::tagged::bytecode::chunk::ByteCodeFunction,
    ) -> TaggedValue {
        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.bytecode_arena.alloc_slot() };
        unsafe {
            // FULL-HEADER WRITE: never partially reuse prior slot bytes.
            std::ptr::write(
                ptr,
                ByteCodeObj {
                    header: VecLikeHeader::new(VecLikeType::ByteCode),
                    data,
                    slot_objects: ByteCodeSlotObjects::EMPTY,
                },
            );
            // BORN-AT-PARITY, unconditionally — the link seam's store (see
            // `link_veclike`).
            (*ptr).header.gc.set_marked(self.mark_parity);
        }
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::bytecode_object_bytes(&*ptr) });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a `make-closure` instance of `proto` whose constant pool is
    /// `constants` and whose GNU code-string object (`aref` slot 1) is
    /// `code`, the prototype's, as GNU's instance copies the prototype's
    /// slot: every other field is `proto`'s (the `Clone` shares its
    /// bytes, decode cell and tiering state, including the execution
    /// certificate), written STRAIGHT INTO the arena slot field by field.
    /// [`ByteCodeFunction::instance_image`] clones those fields before the
    /// slot is claimed. Its destructure is exhaustive, so a new
    /// `ByteCodeFunction` field fails to compile until the image copies it.
    ///
    /// Same chokepoint contract as [`Self::alloc_bytecode`]: a FULL header
    /// write before anything else, every data field written, then the
    /// born-at-parity store — all
    /// before the value exists, so no barrier is needed and the concurrent
    /// claim arm, which reads only pre-cycle objects, never sees the slot
    /// half-written. Same accounting.
    #[inline(never)]
    pub fn alloc_bytecode_instance(
        &mut self,
        proto: &crate::tagged::bytecode::chunk::ByteCodeFunction,
        constants: LispValueVec,
        code: TaggedValue,
        doc_string: TaggedValue,
    ) -> TaggedValue {
        // Every clone BEFORE the slot is claimed: `alloc_slot` marks it
        // allocated, and the sweep would drop whatever a panic left there.
        // The image copies the execution certificate; it does not clear it.
        let image = proto.instance_image();

        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.bytecode_arena.alloc_slot() };
        // SAFETY: `ptr` is a claimed, correctly aligned slot of this heap's
        // bytecode arena. Every field is written exactly once through a raw
        // field pointer (never through a reference to the uninitialized
        // slot), header first, and nothing reads the slot before the value
        // is returned.
        unsafe {
            use std::ptr::addr_of_mut;
            // FULL-HEADER WRITE: never partially reuse prior slot bytes.
            addr_of_mut!((*ptr).header).write(VecLikeHeader::new(VecLikeType::ByteCode));
            image.write(addr_of_mut!((*ptr).data), constants);
            // Pre-publish, like every field above: `code` and `doc_string` are
            // reachable from the prototype, so no barrier is owed.
            addr_of_mut!((*ptr).slot_objects)
                .write(ByteCodeSlotObjects::with_shared_slots(code, doc_string));
            // BORN-AT-PARITY, unconditionally — the link seam's store (see
            // `link_veclike`).
            (*ptr).header.gc.set_marked(self.mark_parity);
        }
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::bytecode_object_bytes(&*ptr) });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a record.
    ///
    /// Allocated from the RECORD ARENA PAGES (task 03/3b): the single
    /// `RecordObj` allocation chokepoint alongside the window-configuration and
    /// tree-sitter-node constructors (same Rust type, distinct tags). One
    /// FULL-header `ptr::write` (a stale kind would type-confuse the Drop of
    /// the garbage slot `Vec`), unconditional born-at-parity store; NO
    /// intrusive-list / addr-set entry (owned via the page-span oracle,
    /// routed by `owns_veclike_object`). The page sweep's `drop_in_place`
    /// frees the record's slot `Vec`. Marking is unchanged (deferred).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_record(&mut self, items: Vec<TaggedValue>) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, items.len() as u64);
        self.alloc_record_like(VecLikeType::Record, items)
    }

    /// Allocate a native opened-font pseudovector (`PVEC_FONT`).  Fonts retain
    /// typed metrics and an exact backend identity, so they are residual
    /// boxed objects rather than pretending to be record slots.
    pub(crate) fn alloc_font(&mut self, data: FontObjectData) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, data.fields.len() as u64);
        let obj = Box::new(FontObj {
            header: VecLikeHeader::new(VecLikeType::Font),
            data,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::font_object_bytes(&*ptr) });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate an opaque `font-entity` pseudovector (`PVEC_FONT`, 14 slots
    /// plus typed host identity metadata).
    pub(crate) fn alloc_font_entity(&mut self, data: FontEntityData) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, data.slots.len() as u64);
        let obj = Box::new(FontEntityObj {
            header: VecLikeHeader::new(VecLikeType::FontEntity),
            data,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::font_entity_object_bytes(&*ptr) });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a window configuration. Structurally a record (`{header, data}`)
    /// but tagged `WindowConfiguration` so it is a distinct pseudovector type.
    /// Shares the record arena (same `RecordObj`).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_window_configuration(&mut self, items: Vec<TaggedValue>) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, items.len() as u64);
        self.alloc_record_like(VecLikeType::WindowConfiguration, items)
    }

    /// Allocate an opaque native tree-sitter parser (`PVEC_TS_PARSER`).
    ///
    /// The same record-arena storage retains its private Lisp slots, while
    /// the immutable native header distinguishes it from Lisp-made records.
    pub(crate) fn alloc_treesit_parser(&mut self, items: Vec<TaggedValue>) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, items.len() as u64);
        self.alloc_record_like(VecLikeType::TsParser, items)
    }

    /// Allocate an opaque native tree-sitter node (`PVEC_TS_NODE`).
    ///
    /// The same record-arena storage retains its private Lisp slots, while
    /// the immutable native header distinguishes it from Lisp-made records.
    pub(crate) fn alloc_treesit_node(&mut self, items: Vec<TaggedValue>) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, items.len() as u64);
        self.alloc_record_like(VecLikeType::TsNode, items)
    }

    /// Allocate an opaque compiled tree-sitter query (`PVEC_TS_COMPILED_QUERY`).
    ///
    /// The same record-arena storage retains its private Lisp slots, while
    /// the immutable native header distinguishes it from Lisp-made records.
    pub(crate) fn alloc_treesit_compiled_query(&mut self, items: Vec<TaggedValue>) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, items.len() as u64);
        self.alloc_record_like(VecLikeType::TsCompiledQuery, items)
    }

    /// Allocate an opaque `font-spec` pseudovector (`PVEC_FONT`, 13 slots).
    pub(crate) fn alloc_font_spec(&mut self, items: Vec<TaggedValue>) -> TaggedValue {
        self.add_memory_use_count(MemoryUseCountSlot::VectorCells, items.len() as u64);
        self.alloc_record_like(VecLikeType::FontSpec, items)
    }

    /// Shared `RecordObj` page allocator for records, window configurations,
    /// tree-sitter nodes, compiled tree-sitter queries, and font-specs.
    /// `add_memory_use_count` is the caller's job (all currently count
    /// `VectorCells`).
    pub(super) fn alloc_record_like(
        &mut self,
        tag: VecLikeType,
        items: Vec<TaggedValue>,
    ) -> TaggedValue {
        debug_assert!(matches!(
            tag,
            VecLikeType::Record
                | VecLikeType::WindowConfiguration
                | VecLikeType::TsParser
                | VecLikeType::TsNode
                | VecLikeType::TsCompiledQuery
                | VecLikeType::FontSpec
        ));
        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.record_arena.alloc_slot() };
        unsafe {
            // FULL-HEADER WRITE: never partially reuse prior slot bytes.
            std::ptr::write(
                ptr,
                RecordObj {
                    header: VecLikeHeader::new(tag),
                    data: items.into(),
                },
            );
            // BORN-AT-PARITY, unconditionally.
            (*ptr).header.gc.set_marked(self.mark_parity);
        }
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(unsafe { Self::record_object_bytes(&*ptr) });
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate an overlay, resolving its precedence identity before the
    /// object is linked or published.
    pub fn alloc_overlay(&mut self, init: crate::heap_types::OverlayDataInit) -> TaggedValue {
        use crate::heap_types::OverlaySerialSource;
        // GNU `compare_overlays`' final branch is address order, which GNU
        // documents as arbitrary. Neomacs makes it deterministic creation
        // order: a fresh Lisp object mints the World's next serial, while an
        // observer copy or image load keeps the identity it carries.
        let serial = match init.serial {
            OverlaySerialSource::Mint => self.overlay_serial.mint(),
            OverlaySerialSource::Preserved(serial) => serial,
        };
        // A resumed image must not hand out a serial at or below one it
        // already contains; this is the load-side "restore to max+1".
        self.overlay_serial.observe(serial);
        let obj = Box::new(OverlayObj {
            header: VecLikeHeader::new(VecLikeType::Overlay),
            data: crate::heap_types::OverlayData::from_init(init, serial),
        });
        let ptr = Box::into_raw(obj);
        let value = unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) };
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<OverlayObj>());
        value
    }

    /// Resume the World's overlay counter above `serial` after an image or
    /// mapped-object load bypassed [`Self::alloc_overlay`]. Never lowers it.
    #[inline]
    pub fn observe_overlay_serial(&mut self, serial: crate::heap_types::OverlaySerial) {
        self.overlay_serial.observe(serial);
    }

    /// Allocate a marker.
    pub fn alloc_marker(&mut self, data: crate::heap_types::LispMarker) -> TaggedValue {
        // Page-only (GNU `marker_block`): a freed slot is reused from the
        // class free list, so `save-excursion`'s make/free churn cycles
        // through a few cache-warm slots instead of scattering `Box`es
        // across the general heap.
        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.marker_arena.alloc_slot() };
        unsafe {
            // FULL-HEADER WRITE: never partially reuse prior slot bytes.
            std::ptr::write(
                ptr,
                MarkerObj {
                    header: VecLikeHeader::new(VecLikeType::Marker),
                    data,
                },
            );
            // BORN-AT-PARITY, unconditionally.
            (*ptr).header.gc.set_marked(self.mark_parity);
        }
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<MarkerObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a bignum (arbitrary-precision integer) from the BIGNUM ARENA
    /// PAGES.
    ///
    /// GNU `make_bignum_bits` (`src/bignum.c:94`): a pseudovector slot from
    /// a vector block, never a malloc of its own; the limbs stay the
    /// `Integer`'s own vector (GNU: the `mpz_t` limbs GMP mallocs). The caller
    /// is responsible for the value being outside fixnum range —
    /// `Value::make_integer` is the canonical fixnum-or-bignum constructor
    /// that delegates here only when promotion is needed.
    ///
    /// Page bignums are OWNED via the page-span oracle (routed by
    /// `owns_veclike_object`) and are NOT `link_veclike`d: no intrusive-list
    /// node and no `non_cons_object_addrs` insert, so the sweep neither walks
    /// a list nor hash-removes per bignum. The page sweep is their only
    /// reclaimer; `free_gc_object`'s Bignum arm stays the residual-Box seam.
    pub fn alloc_bignum(&mut self, value: Integer) -> TaggedValue {
        self.alloc_bignum_inline(value)
    }

    /// [`Self::alloc_bignum`] inlined into its caller: for the out-of-line
    /// arithmetic kernels, so the result's fields go from registers straight
    /// into the slot instead of through a by-value `Integer` copy the kernel's
    /// narrow stores cannot forward to. Every other caller keeps the call.
    ///
    /// One FULL-header `ptr::write` (a reused slot's stale bytes must never
    /// leak into the new object) with the born-at-parity mark in the same
    /// store sequence — allocate-black during a mark/sweep, pre-armed white
    /// for the next `begin_collection` flip otherwise — before the pointer
    /// escapes (the `alloc_float_inline` pattern).
    #[inline(always)]
    pub(crate) fn alloc_bignum_inline(&mut self, value: Integer) -> TaggedValue {
        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.bignum_arena.alloc_slot() };
        unsafe {
            std::ptr::write(
                ptr,
                BignumObj {
                    header: VecLikeHeader::with_gc(
                        GcHeader::new_marked(HeapObjectKind::VecLike, self.mark_parity),
                        VecLikeType::Bignum,
                    ),
                    value,
                },
            );
        }
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        // Pacing unchanged: the 56-byte object, as for the boxed bignum. GNU
        // does not count GMP limb memory toward `consing_until_gc` either.
        self.note_allocation_bytes(size_of::<BignumObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a symbol-with-pos object from the SYMBOL-WITH-POS ARENA PAGES
    /// (task 03/3b). `sym` must be a bare symbol, `pos` must be a fixnum.
    ///
    /// POD-like: `SymbolWithPosObj` is two `Copy` Values (no payload, no
    /// Drop), so the class behaves like FloatObj — the sweep/teardown
    /// `drop_in_place` walk compiles out. Still one FULL-header `ptr::write`
    /// (the ownership oracle and every header read demand fully-initialized
    /// slot bytes) + the born-at-parity store; NO intrusive-list / addr-set
    /// entry (owned via the page-span oracle, routed by owns_veclike_object;
    /// free_gc_object's SymbolWithPos arm stays the residual-Box seam).
    pub fn alloc_symbol_with_pos(&mut self, sym: TaggedValue, pos: TaggedValue) -> TaggedValue {
        // SAFETY: the `ptr::write` immediately below initializes the slot header and payload.
        let ptr = unsafe { self.symbol_with_pos_arena.alloc_slot() };
        unsafe {
            // FULL-HEADER WRITE: never partially reuse prior slot bytes.
            std::ptr::write(
                ptr,
                SymbolWithPosObj {
                    header: VecLikeHeader::new(VecLikeType::SymbolWithPos),
                    sym,
                    pos,
                },
            );
            // BORN-AT-PARITY, unconditionally.
            (*ptr).header.gc.set_marked(self.mark_parity);
        }
        // SAFETY: `ptr` was just allocated on this heap with an initialized `GcHeader`.
        unsafe { self.note_black_born(ptr.cast()) };
        // SAFETY: `ptr` points to the initialized `GcHeader` just allocated above.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<SymbolWithPosObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate a finalizer object (GNU `Fmake_finalizer`). Registered in
    /// `finalizer_registry` so mark termination can detect when the object
    /// becomes unreachable and queue `function` to run after that cycle.
    /// GNU accepts any object as the function; callers do not validate it.
    pub fn alloc_finalizer(&mut self, function: TaggedValue) -> TaggedValue {
        let obj = Box::new(FinalizerObj {
            header: VecLikeHeader::new(VecLikeType::Finalizer),
            function,
        });
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.finalizer_registry.push(ptr);
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<FinalizerObj>());
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate an SQLite database or statement object with GNU print metadata.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_sqlite_with_kind(
        &mut self,
        id: i64,
        kind: crate::tagged::header::SqliteObjKind,
    ) -> TaggedValue {
        let obj = Box::new(SqliteObj::new(id, kind));
        let owned_bytes = obj.owned_bytes();
        let ptr = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(ptr as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(owned_bytes);
        unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) }
    }

    /// Allocate an SQLite database or statement object with empty print metadata (for tests).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn alloc_sqlite(&mut self, is_statement: bool, id: i64) -> TaggedValue {
        let kind = if is_statement {
            crate::tagged::header::SqliteObjKind::Statement {
                db_ptr: 0,
                stmt_ptr: 0,
                name: crate::foreign_bytes::ForeignBytes::default(),
            }
        } else {
            crate::tagged::header::SqliteObjKind::Database {
                db_ptr: 0,
                name: crate::foreign_bytes::ForeignBytes::default(),
            }
        };
        self.alloc_sqlite_with_kind(id, kind)
    }

    /// Allocate a user-pointer object for dynamic module API.
    ///
    /// # Safety
    ///
    /// `ptr` is null or owned by `finalizer`. The collector may call
    /// `finalizer` with `ptr` once, on this heap's thread, after the object
    /// is unreachable.
    pub unsafe fn alloc_user_ptr(
        &mut self,
        ptr: *mut std::ffi::c_void,
        finalizer: EmacsFinalizer,
    ) -> TaggedValue {
        // SAFETY: caller upholds `alloc_user_ptr`'s ownership contract.
        unsafe {
            self.alloc_user_ptr_with_affinity(
                ptr,
                finalizer,
                crate::tagged::header::ModuleThreadAffinity::EvaluatorThread,
            )
        }
    }

    /// Allocate a [`UserPtrObj`] with an explicit [`ModuleThreadAffinity`]
    /// governing which thread invokes `finalizer` on GC sweep.
    ///
    /// # Safety
    /// Same contract as [`Self::alloc_user_ptr`].
    pub unsafe fn alloc_user_ptr_with_affinity(
        &mut self,
        ptr: *mut std::ffi::c_void,
        finalizer: EmacsFinalizer,
        thread_affinity: crate::tagged::header::ModuleThreadAffinity,
    ) -> TaggedValue {
        let obj = Box::new(UserPtrObj {
            header: VecLikeHeader::new(VecLikeType::UserPtr),
            ptr,
            finalizer,
            thread_affinity,
        });
        let raw = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(raw as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<UserPtrObj>());
        unsafe { TaggedValue::from_veclike_ptr(raw as *const VecLikeHeader) }
    }

    /// Allocate a module-function object for dynamic module API.
    ///
    /// # Safety
    ///
    /// `subr` is a valid module `emacs_function`. `funcall` jumps to it, so
    /// a garbage pointer is undefined behavior. `data` stays valid for every
    /// later invocation.
    pub unsafe fn alloc_module_function(
        &mut self,
        min_arity: isize,
        max_arity: isize,
        subr: *const std::ffi::c_void,
        data: *mut std::ffi::c_void,
        documentation: TaggedValue,
        interactive_form: TaggedValue,
    ) -> TaggedValue {
        // SAFETY: delegated directly to `alloc_module_function_with_affinity`
        // with the exact same caller contract on `subr` and `data`.
        unsafe {
            self.alloc_module_function_with_affinity(
                min_arity,
                max_arity,
                subr,
                data,
                documentation,
                interactive_form,
                crate::tagged::header::ModuleThreadAffinity::EvaluatorThread,
            )
        }
    }

    /// Allocate a [`ModuleFunctionObj`] with an explicit [`ModuleThreadAffinity`].
    ///
    /// # Safety
    /// Same requirements as [`Self::alloc_module_function`].
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn alloc_module_function_with_affinity(
        &mut self,
        min_arity: isize,
        max_arity: isize,
        subr: *const std::ffi::c_void,
        data: *mut std::ffi::c_void,
        documentation: TaggedValue,
        interactive_form: TaggedValue,
        thread_affinity: crate::tagged::header::ModuleThreadAffinity,
    ) -> TaggedValue {
        let obj = Box::new(ModuleFunctionObj {
            header: VecLikeHeader::new(VecLikeType::ModuleFunction),
            min_arity,
            max_arity,
            subr,
            data,
            finalizer: None,
            documentation,
            interactive_form,
            thread_affinity,
            finalizer_affinity: thread_affinity,
        });
        let raw = Box::into_raw(obj);
        // SAFETY: newly boxed object has an initialized `VecLikeHeader` and has not been linked yet.
        unsafe { self.link_veclike(raw as *mut VecLikeHeader) };
        self.current_mutator_gc_mut().allocated_count += 1;
        self.note_allocation_bytes(size_of::<ModuleFunctionObj>());
        unsafe { TaggedValue::from_veclike_ptr(raw as *const VecLikeHeader) }
    }
}

impl TaggedHeap {
    /// # Safety
    /// `header` must point to a live, initialized `VecLikeHeader`.
    pub(super) unsafe fn veclike_payload_layout(header: *const VecLikeHeader) -> PayloadLayout {
        unsafe {
            match (*header).type_tag {
                VecLikeType::Vector => {
                    Self::value_vec_payload_layout(&(*(header as *const VectorObj)).data)
                }
                VecLikeType::Lambda => {
                    let object = &*(header as *const LambdaObj);
                    Self::closure_payload_layout(&object.data, object.parsed_params.get())
                }
                VecLikeType::Macro => {
                    let object = &*(header as *const MacroObj);
                    Self::closure_payload_layout(&object.data, object.parsed_params.get())
                }
                VecLikeType::ByteCode => {
                    Self::bytecode_payload_layout(&*(header as *const ByteCodeObj))
                }
                VecLikeType::Record
                | VecLikeType::WindowConfiguration
                | VecLikeType::TsParser
                | VecLikeType::TsNode
                | VecLikeType::TsCompiledQuery
                | VecLikeType::FontSpec => {
                    Self::value_vec_payload_layout(&(*(header as *const RecordObj)).data)
                }
                VecLikeType::Font => {
                    Self::value_vec_payload_layout(&(*(header as *const FontObj)).data.fields)
                }
                VecLikeType::FontEntity => {
                    Self::value_vec_payload_layout(&(*(header as *const FontEntityObj)).data.slots)
                }
                VecLikeType::CharTable => {
                    Self::value_vec_payload_layout(&(*(header as *const CharTableObj)).extras)
                }
                VecLikeType::SubCharTable => {
                    Self::value_vec_payload_layout(&(*(header as *const SubCharTableObj)).contents)
                }
                VecLikeType::Obarray => {
                    Self::value_vec_payload_layout(&(*(header as *const ObarrayObj)).buckets)
                }
                VecLikeType::Thread => {
                    let payload = &(*(header as *const ThreadObj)).payload;
                    Self::threading_payload_layout(
                        payload.logical_backing_bytes(),
                        payload.backing_bytes(),
                    )
                }
                VecLikeType::Mutex => {
                    let payload = &(*(header as *const MutexObj)).payload;
                    Self::threading_payload_layout(
                        payload.logical_backing_bytes(),
                        payload.backing_bytes(),
                    )
                }
                VecLikeType::CondVar => {
                    let payload = &(*(header as *const CondVarObj)).payload;
                    Self::threading_payload_layout(
                        payload.logical_backing_bytes(),
                        payload.backing_bytes(),
                    )
                }
                VecLikeType::Sqlite => {
                    let bytes = (*(header as *const SqliteObj)).name_storage_bytes();
                    PayloadLayout {
                        logical_bytes: bytes,
                        capacity_bytes: bytes,
                        owned: bytes != 0,
                        mapped: false,
                    }
                }
                VecLikeType::Bignum
                | VecLikeType::Marker
                | VecLikeType::Overlay
                | VecLikeType::Finalizer
                | VecLikeType::SymbolWithPos
                | VecLikeType::UserPtr
                | VecLikeType::Process
                | VecLikeType::Frame
                | VecLikeType::Window
                | VecLikeType::BoolVector
                | VecLikeType::Buffer
                | VecLikeType::HashTable
                | VecLikeType::Terminal
                | VecLikeType::Subr
                | VecLikeType::Xwidget
                | VecLikeType::XwidgetView
                | VecLikeType::ModuleFunction
                | VecLikeType::Timer
                | VecLikeType::SurfaceHandle
                | VecLikeType::VideoHandle => PayloadLayout::default(),
            }
        }
    }

    fn threading_payload_layout(logical_bytes: usize, capacity_bytes: usize) -> PayloadLayout {
        PayloadLayout {
            logical_bytes,
            capacity_bytes,
            owned: capacity_bytes != 0,
            mapped: false,
        }
    }
}
