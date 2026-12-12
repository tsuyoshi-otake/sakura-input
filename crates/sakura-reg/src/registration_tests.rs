use super::*;
use windows::Win32::Foundation::E_FAIL;

#[test]
fn both_registration_views_roll_back_on_partial_write_or_profile_failure() {
    let old = Path::new("old/native.dll");
    let new = Path::new("new/native.dll");
    let wow = Path::new("new/wow.dll");
    let changes = [
        (RegistryView::Bits32, wow, None),
        (RegistryView::Native, new, Some(old)),
    ];
    for fail_at in 0..=3 {
        let mut calls = Vec::new();
        let mut published = false;
        let result = register_pair(
            changes,
            |view, path| {
                calls.push((view, path.map(Path::to_owned)));
                if calls.len() == fail_at {
                    return Err(Error::from_hresult(E_FAIL));
                }
                Ok(())
            },
            || {
                published = true;
                if fail_at == 3 {
                    return Err(Error::from_hresult(E_FAIL));
                }
                Ok(())
            },
        );
        assert_eq!(result.is_ok(), fail_at == 0);
        assert_eq!(published, fail_at == 0 || fail_at == 3);
        let mut expected = vec![(RegistryView::Bits32, Some(wow.to_owned()))];
        if fail_at != 1 {
            expected.push((RegistryView::Native, Some(new.to_owned())));
        }
        if fail_at >= 2 {
            expected.push((RegistryView::Native, Some(old.to_owned())));
        }
        if fail_at > 0 {
            expected.push((RegistryView::Bits32, None));
        }
        assert_eq!(calls, expected);
    }
}

#[test]
fn failed_native_restore_still_restores_the_previous_wow64_dll() {
    let old_x86 = Path::new("old/wow.dll");
    let mut restored = false;
    let result = register_pair(
        [
            (
                RegistryView::Bits32,
                Path::new("new/wow.dll"),
                Some(old_x86),
            ),
            (RegistryView::Native, Path::new("new/native.dll"), None),
        ],
        |view, path| {
            if path.is_none() {
                return Err(Error::from_hresult(E_FAIL));
            }
            restored |= view == RegistryView::Bits32 && path == Some(old_x86);
            Ok(())
        },
        || Err(Error::from_hresult(E_FAIL)),
    );
    assert!(restored);
    assert!(result.unwrap_err().to_string().contains("restore Native"));
}
