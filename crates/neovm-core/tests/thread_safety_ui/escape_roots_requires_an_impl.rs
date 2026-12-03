use neovm_eval::owner_escape_contract::EscapeRoots;

// A ticketed owner escape may return only a type that says which Lisp values
// it holds outside the Context (`EscapeRoots`): the ticket carries them to the
// keeper, which installs them as the owner's roots before the grant is
// retired. There is no blanket or default impl, so a new escape arm with a
// new return type does not build until it names its roots.
struct FreshValueInARustLocal;

fn escape_returns<R: EscapeRoots>(_result: R) {}

fn main() {
    escape_returns(FreshValueInARustLocal);
}
