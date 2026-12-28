use std::path::Path;

use super::*;

#[test]
fn canonical_app_user_model_id_satisfies_microsoft_constraints() {
    let id = WindowsAppUserModelId::NEOMACS.as_str();
    assert_eq!(id, "com.neomacs.Neomacs");
    assert!(!id.is_empty());
    assert!(id.len() <= WindowsAppUserModelId::MAX_LEN);
    assert!(id.is_ascii());
    assert!(!id.chars().any(char::is_whitespace));
    assert!(id.split('.').all(|segment| !segment.is_empty()));
    assert!(id.split('.').count() >= 2);

    let wide = WindowsAppUserModelId::NEOMACS.to_wide_nul();
    assert_eq!(wide.last(), Some(&0));
    assert_eq!(
        String::from_utf16(&wide[..wide.len() - 1]).unwrap(),
        WindowsAppUserModelId::NEOMACS.as_str()
    );
}

#[test]
fn relaunch_target_prefers_sibling_runneomacs_when_present() {
    let editor = Path::new(r"C:\Users\alice\AppData\Local\Programs\NEO Emacs\bin\neomacs.exe");
    let expected_launcher =
        Path::new(r"C:\Users\alice\AppData\Local\Programs\NEO Emacs\bin\runneomacs.exe");

    let spec = WindowsTaskbarRelaunchSpec::for_executable(editor, |path| path == expected_launcher);

    assert_eq!(
        spec.target(),
        &WindowsRelaunchTarget::GuiLauncher(expected_launcher.to_path_buf())
    );
    assert!(spec.target().is_gui_launcher());
    assert_eq!(
        spec.relaunch_command(),
        r#""C:\Users\alice\AppData\Local\Programs\NEO Emacs\bin\runneomacs.exe""#
    );
    assert_eq!(spec.app_id(), WindowsAppUserModelId::NEOMACS);
    assert_eq!(spec.display_name(), WindowsRelaunchDisplayName::NEOMACS);
    assert_eq!(
        spec.icon_resource(),
        r"C:\Users\alice\AppData\Local\Programs\NEO Emacs\bin\runneomacs.exe,0"
    );
}

#[test]
fn relaunch_target_falls_back_to_editor_when_launcher_absent() {
    let editor = Path::new(r"C:\dev\neomacs\target\release\neomacs.exe");
    let spec = WindowsTaskbarRelaunchSpec::for_executable(editor, |_| false);

    assert_eq!(
        spec.target(),
        &WindowsRelaunchTarget::EditorFallback(editor.to_path_buf())
    );
    assert!(!spec.target().is_gui_launcher());
    assert_eq!(
        spec.relaunch_command(),
        r#""C:\dev\neomacs\target\release\neomacs.exe""#
    );
    assert_eq!(
        spec.icon_resource(),
        r"C:\dev\neomacs\target\release\neomacs.exe,0"
    );
}

#[test]
fn relaunch_command_strips_verbatim_prefixes_and_preserves_unicode() {
    let local_verbatim = Path::new(r"\\?\C:\Users\中文 用户\NEO Emacs\bin\runneomacs.exe");
    assert_eq!(
        quote_windows_relaunch_command(local_verbatim),
        r#""C:\Users\中文 用户\NEO Emacs\bin\runneomacs.exe""#
    );
    let spec = WindowsTaskbarRelaunchSpec::for_executable(local_verbatim, |_| false);
    assert_eq!(
        spec.icon_resource(),
        r"C:\Users\中文 用户\NEO Emacs\bin\runneomacs.exe,0"
    );

    let unc_verbatim = Path::new(r"\\?\UNC\fileserver\apps\NEO Emacs\bin\runneomacs.exe");
    assert_eq!(
        quote_windows_relaunch_command(unc_verbatim),
        r#""\\fileserver\apps\NEO Emacs\bin\runneomacs.exe""#
    );
}
