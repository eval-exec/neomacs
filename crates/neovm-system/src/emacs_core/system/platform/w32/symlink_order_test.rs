/// GNU `create_symbolic_link` restores the privilege and reverts impersonation
/// (`src/w32.c:1240-1242`) before `symlink` reads `GetLastError`
/// (`src/w32.c:6188-6196`). A successful `AdjustTokenPrivileges` leaves
/// `ERROR_SUCCESS`, so a read taken while the guard is still alive is not
/// the code GNU maps.
#[test]
fn get_last_error_is_read_after_the_privilege_guard_drops() {
    let src = include_str!("filesystem.rs");
    let start = src
        .find("fn create_symbolic_link_after_privilege")
        .expect("create_symbolic_link_after_privilege");
    let body = &src[start..];
    let end = body[1..]
        .find("\nfn ")
        .map(|index| index + 1)
        .unwrap_or(body.len());
    let body = &body[..end];
    let drop_at = body.find("drop(guard)").expect("drop(guard)");
    let read_at = body.find("GetLastError()").expect("GetLastError");
    assert!(
        drop_at < read_at,
        "GetLastError follows drop(guard) (w32.c:1241-1242, then 6188)"
    );
}
