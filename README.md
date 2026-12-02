# Wayland Glance

Wayland Glance uses a webcam to move the pointer and keyboard focus between monitors and switch keyboard focus between visible windows in KDE Plasma on Wayland. The app is written in Rust. A native C++ KWin effect moves the pointer and activates windows inside the compositor.

## Getting started

1. After installing for the first time, log out of Plasma and log back in.
2. Open **Wayland Glance** from the application launcher.
3. In the system tray, choose **Calibrate…** and complete the **Near**, **Medium**, and **Far** passes. For each pass, move to the requested distance and use the live preview to check that both eyes are visible. Click **Start** and look at the blue dots on each monitor without changing your distance. When the target moves to another monitor, a three-second countdown appears in the center of that monitor. At the end of each pass, keep looking at the center dot while shifting your head a little to the left, then to the right. If the camera loses sight of your eyes, the preview reappears and sampling waits for you to return to the frame.
4. Tracking starts after a successful calibration. Press **Meta+Alt+G** or use the tray menu to pause and resume. Pausing releases the camera.

Calibration is specific to your camera and monitor layout. When tracking, the app estimates distance from your face size in the frame, accounts for eye height and head tilt, and blends the closest calibration profiles. The previous calibration stays available until all three passes succeed. Calibrate again if you change your camera or monitor layout. The default camera is `/dev/video0`. To select another camera, run `wayland-glance --camera /dev/video2`.

Camera frames are processed locally and never recorded. The file `~/.config/wayland-glance/calibration.json` stores numerical calibration parameters.

- **Switch monitors.** Hold your gaze on another monitor for about 300 ms. The pointer returns to its last position on that monitor, with a margin from the edge.
- **Switch windows on one monitor.** Look near the center of the target window for about 500 ms. The pointer stays in place. For two visible windows side by side on the lower monitor, the app uses the horizontal gaze position and holds focus near the boundary. Switching monitors takes priority.
- **Keep focus while typing.** Gaze-based switching waits after typing or mouse input. KWin also blocks switching while a mouse button is held, during a drag, when an app confines the pointer, or while the session is locked.

After calibration, the app reports accuracy for each distance. It evaluates each target using a model trained on the other targets. The report includes mean absolute error on the X and Y axes, how many frames contained both eyes, and how many gaze estimates the app produced. The full report is saved as `calibration-quality-*.json` in `~/.local/state/wayland-glance/`.

## Settings

Open **Settings…** from the tray.

- **Language.** Choose **English**, **Українська**, or **System language**. The system option uses Ukrainian for a Ukrainian locale and English for all other locales. Click **Apply**, then restart Wayland Glance.
- **Sensitivity.** Adjust vertical sensitivity across all monitors and horizontal sensitivity for each monitor. Use 100% sensitivity and zero offset for the calibrated behavior. If your gaze consistently lands too high, low, or far to one side, adjust the offset in the opposite direction.
- **Switch between monitors only.** Use gaze to move between monitors while the mouse and keyboard control focus within a monitor.

- **Resume after typing / using the mouse.** Set the two delays independently from 0 to 10,000 ms. The defaults are 1,500 ms after typing or editing and 450 ms after mouse movement, clicks, or scrolling. Set a delay to 0 to remove the wait for that input. The usual gaze dwell still applies.
- **Keyboard shortcuts…** Opens the **KWin** section in the native KDE shortcut editor. Search for **Wayland Glance** to change the pause/resume and correction shortcuts. Apply shortcut changes in the KDE editor.

Settings are saved in `~/.config/wayland-glance/sensitivity.json`.

## Focus diagnostics

While looking at a missed target, press **Meta+Alt+M**, then left-click exactly where you were looking within 10 seconds. Both monitors turn translucent gray while you mark the point. Gaze switching waits until you click or the prompt times out. The click still goes to the window as usual. The app saves the recent gaze features, predicted position, KWin decision, and clicked point in a local `correction-*.json` file under `~/.local/state/wayland-glance/`. When the three closest matching reports agree on the intended monitor, the app can use them to correct a cross-monitor mistake. The same-monitor window focus still uses the calibrated gaze estimate. The correction applies to similar gaze features and head positions for the current calibration. Recalibrating starts a new set of corrections.

Run `wayland-glance --diagnostics` to show diagnostic actions in the tray.

- **Focus diagnostics · 15 s.** Start this action while tracking is active, then look between windows until recording ends. The tray confirms when the recording is saved, and the notification gives the path to a `focus-*.jsonl` file in `~/.local/state/wayland-glance/`. It records gaze estimates, window coordinates, and KWin decisions. It does not record camera frames, window titles, or typed text.
- **Vertical test…** Look at a fixed dot on the lower monitor with your head at its usual height, then slightly higher and lower. Use the camera preview to check each position. The `vertical-*.json` report includes median vertical error in pixels, eye height in the frame, relative face size, and sample counts. Your saved calibration remains available after the test.

## Build and install

You need Rust, OpenCV 5, Clang, GTK 4.10 or later, CMake, headers for your installed version of KWin and KDE Frameworks, Extra CMake Modules, Vulkan headers, pkg-config, and libepoxy development files. The effect was tested with KWin 6.8.3. Rebuild it against the matching headers after upgrading KWin.

```sh
cargo test --locked
cargo build --locked
cmake -S kwin -B build/kwin
cmake --build build/kwin
./install-user.sh
```

The installer puts the effect in a separate Qt plugin directory and adds that directory to the KWin user service. It leaves your current Plasma session running.

```sh
wayland-glance --check
wayland-glance --probe-camera
```

## Uninstall

Quit Wayland Glance from the tray. Remove the binary, launcher, plugin, and KWin user service setting added by the installer.

```sh
rm -f -- "$HOME/.local/bin/wayland-glance" \
  "${XDG_DATA_HOME:-$HOME/.local/share}/applications/org.zeyrank.WaylandGlance.desktop" \
  "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/plasma-kwin_wayland.service.d/wayland-glance.conf"
rm -r -- "$HOME/.local/lib/wayland-glance"
systemctl --user daemon-reload
```

Log out of Plasma and back in to reload KWin's startup settings. Calibration and settings are stored in `${XDG_CONFIG_HOME:-~/.config}/wayland-glance/`. Diagnostic reports are stored in `${XDG_STATE_HOME:-~/.local/state}/wayland-glance/`.

The [YuNet face detection model](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet) is distributed under the [MIT license](assets/YuNet-LICENSE).
