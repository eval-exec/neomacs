use super::{IdentityDetail, Ownership, Principal, PrincipalName};
use neovm_value::system_vocab::posix_lookup;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub(super) fn query(_path: &Path, metadata: &fs::Metadata, detail: IdentityDetail) -> Ownership {
    let uid = metadata.uid();
    let gid = metadata.gid();
    // These are the NSS lookups; skip them entirely when
    // the caller only wants the numbers, which is what `id-format' anything
    // other than `string' means.
    let names = matches!(detail, IdentityDetail::WithNames);
    Ownership {
        user: Principal {
            id: i64::from(uid),
            name: names
                .then(|| posix_lookup::lookup_user_name(uid))
                .flatten()
                .map(PrincipalName::Undecoded),
        },
        group: Principal {
            id: i64::from(gid),
            name: names
                .then(|| posix_lookup::lookup_group_name(gid))
                .flatten()
                .map(PrincipalName::Undecoded),
        },
    }
}
