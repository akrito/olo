//! Camera: what happens when another program asks for a photo or a
//! video, and whether photos and videos are saved mirrored.

use crate::form::Ui;

pub fn ui(ui: &mut Ui) {
    let camera = ui.s.camera.clone();
    ui.bbox("Other Programs", |ui| {
        ui.check_wrapped("Confirm on Screen", camera.confirms(), |s, on| s.camera.confirm_on_screen = Some(on));
        ui.note("When another program asks for a photo or a video, Camera names the camera, the microphone and where the file goes, and waits for your OK before its countdown.");
    });
    ui.bbox("Saving", |ui| {
        ui.check_wrapped("Save photos and videos as the preview shows them", camera.saves_as_previewed(), |s, on| s.camera.save_as_previewed = Some(on));
        ui.note("When this is off, Camera saves what the camera sees, so text reads the right way round. When it is on, photos and videos are mirrored whenever the preview is.");
    });
}
