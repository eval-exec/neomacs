/// Compiler instrumentation selected by the source-owned build command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PgoInstrumentation {
    None,
    ProfileGenerate,
}
