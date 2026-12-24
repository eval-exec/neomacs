//! Platform abstraction layer for file-name expansion (`expand-file-name`):
//! path separator normalization, Windows drive-letter canonicalization,
//! `HOME` / passwd user lookup, and system-absolute path predicates.

std::cfg_select! {
    unix => {
        mod unix;
        pub(super) use self::unix::{
            NormalizedByteInputs, NormalizedStrInputs, current_dir_bytes, current_dir_string,
            current_user_home_bytes, default_home_when_unset_in_process_env, env_home_key_matches,
            home_env_bytes, lisp_file_name_absolute_system_p, user_homedir, user_homedir_bytes,
        };
    }
    windows => {
        mod windows;
        pub(super) use self::windows::{
            NormalizedByteInputs, NormalizedStrInputs, current_dir_bytes, current_dir_string,
            current_user_home_bytes, default_home_when_unset_in_process_env, env_home_key_matches,
            home_env_bytes, lisp_file_name_absolute_system_p, user_homedir, user_homedir_bytes,
        };
    }
    _ => {
        mod other;
        pub(super) use self::other::{
            NormalizedByteInputs, NormalizedStrInputs, current_dir_bytes, current_dir_string,
            current_user_home_bytes, default_home_when_unset_in_process_env, env_home_key_matches,
            home_env_bytes, lisp_file_name_absolute_system_p, user_homedir, user_homedir_bytes,
        };
    }
}
