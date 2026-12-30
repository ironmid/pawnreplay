//! Argument types of the standard open.mp callbacks, so strings come back as strings.
//!
//! The AMX stack only holds cells; without this the recorder cannot tell a player id
//! from an address into the script's string memory. Callbacks not listed here are
//! recorded with raw cells (and strings in them are guessed when replayed).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    I,
    F,
    S,
}

use Kind::{F, I, S};

pub fn kinds(name: &str) -> Option<&'static [Kind]> {
    let kinds: &'static [Kind] = match name {
        "OnGameModeInit" | "OnGameModeExit" | "OnFilterScriptInit" | "OnFilterScriptExit" => &[],
        "OnPlayerConnect"
        | "OnPlayerSpawn"
        | "OnPlayerEnterCheckpoint"
        | "OnPlayerLeaveCheckpoint"
        | "OnPlayerEnterRaceCheckpoint"
        | "OnPlayerLeaveRaceCheckpoint"
        | "OnPlayerUpdate"
        | "OnPlayerExitedMenu"
        | "OnPlayerCancelTextDrawSelection"
        | "OnPlayerCancelPlayerTextDrawSelection"
        | "OnVehicleSpawn"
        | "OnObjectMoved"
        | "OnPlayerRequestSpawn" => &[I],
        "OnPlayerDisconnect"
        | "OnPlayerRequestClass"
        | "OnPlayerExitVehicle"
        | "OnPlayerPickUpPickup"
        | "OnPlayerSelectedMenuRow"
        | "OnPlayerEnterGangZone"
        | "OnPlayerLeaveGangZone"
        | "OnPlayerClickGangZone"
        | "OnPlayerStreamIn"
        | "OnPlayerStreamOut"
        | "OnVehicleDeath"
        | "OnPlayerClickPlayerTextDraw"
        | "OnPlayerClickTextDraw"
        | "OnPlayerFinishedDownloading"
        | "OnPlayerRequestDownload" => &[I, I],
        "OnPlayerDeath"
        | "OnPlayerStateChange"
        | "OnPlayerEnterVehicle"
        | "OnPlayerKeyStateChange"
        | "OnPlayerClickPlayer"
        | "OnPlayerInteriorChange" => &[I, I, I],
        "OnPlayerText" | "OnPlayerCommandText" => &[I, S],
        "OnRconCommand" => &[S],
        "OnDialogResponse" => &[I, I, I, I, S],
        "OnRconLoginAttempt" => &[S, S, I],
        "OnPlayerClickMap" => &[I, F, F, F],
        "OnPlayerTakeDamage" | "OnPlayerGiveDamage" => &[I, I, F, I, I],
        "OnPlayerSelectObject" => &[I, I, I, I, F, F, F],
        "OnPlayerWeaponShot" => &[I, I, I, F, F, F],
        _ => return None,
    };
    Some(kinds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_string_callbacks() {
        assert_eq!(kinds("OnPlayerCommandText"), Some(&[I, S][..]));
        assert_eq!(kinds("OnDialogResponse"), Some(&[I, I, I, I, S][..]));
        assert_eq!(kinds("OnPlayerTakeDamage"), Some(&[I, I, F, I, I][..]));
    }

    #[test]
    fn unknown_callback_is_not_guessed() {
        assert_eq!(kinds("OnSomethingCustom"), None);
    }
}
