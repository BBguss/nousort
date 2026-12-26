//! Known folders (`FOLDERID_*`), so redirected and OneDrive folders resolve correctly.

use std::path::PathBuf;

use windows::core::GUID;
use windows::Win32::UI::Shell::{
    SHGetKnownFolderPath, FOLDERID_CameraRoll, FOLDERID_Contacts, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
    FOLDERID_Favorites, FOLDERID_Links, FOLDERID_Music, FOLDERID_Objects3D, FOLDERID_Pictures, FOLDERID_Playlists,
    FOLDERID_Profile, FOLDERID_Public, FOLDERID_PublicDesktop, FOLDERID_PublicDocuments, FOLDERID_PublicDownloads,
    FOLDERID_PublicMusic, FOLDERID_PublicPictures, FOLDERID_PublicVideos, FOLDERID_SavedGames, FOLDERID_SavedPictures,
    FOLDERID_SavedSearches, FOLDERID_Screenshots, FOLDERID_SkyDrive, FOLDERID_Videos, KF_FLAG_DEFAULT,
};

use crate::core::KnownFolder;
use crate::util::take_co_string;

fn id(k: KnownFolder) -> GUID {
    match k {
        KnownFolder::Downloads => FOLDERID_Downloads,
        KnownFolder::Desktop => FOLDERID_Desktop,
        KnownFolder::Documents => FOLDERID_Documents,
        KnownFolder::Pictures => FOLDERID_Pictures,
        KnownFolder::Videos => FOLDERID_Videos,
        KnownFolder::Music => FOLDERID_Music,
        KnownFolder::Profile => FOLDERID_Profile,
    }
}

/// Other folders Windows made for the user; where they are now, if they exist.
pub fn special() -> Vec<PathBuf> {
    [
        FOLDERID_SavedGames,
        FOLDERID_Contacts,
        FOLDERID_Links,
        FOLDERID_SavedSearches,
        FOLDERID_Favorites,
        FOLDERID_Objects3D,
        FOLDERID_CameraRoll,
        FOLDERID_Screenshots,
        FOLDERID_SavedPictures,
        FOLDERID_Playlists,
        FOLDERID_SkyDrive,
        FOLDERID_Public,
        FOLDERID_PublicDesktop,
        FOLDERID_PublicDocuments,
        FOLDERID_PublicDownloads,
        FOLDERID_PublicMusic,
        FOLDERID_PublicPictures,
        FOLDERID_PublicVideos,
    ]
    .iter()
    .filter_map(|id| unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok())
    .map(|p| PathBuf::from(unsafe { take_co_string(p) }))
    .collect()
}

/// The folder's current location. Falls back to `%USERPROFILE%\<Name>` (or the
/// profile itself) if the shell lookup fails, which only happens on broken setups.
pub fn folder(k: KnownFolder) -> PathBuf {
    match unsafe { SHGetKnownFolderPath(&id(k), KF_FLAG_DEFAULT, None) } {
        Ok(p) => PathBuf::from(unsafe { take_co_string(p) }),
        Err(e) => {
            log::warn!("known folder {} lookup failed: {e}", k.name());
            let profile =
                std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
            match k {
                KnownFolder::Profile => profile,
                _ => profile.join(k.name()),
            }
        }
    }
}
