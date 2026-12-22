# Devices for the app

## What can run it

- **Android 5.0 or later.** Automatic tests run on Android 9 and 15, on emulators.
- **A PoC handheld must run Android and allow installing an APK.** Many PoC handhelds do not; those cannot run this app.
- With or without a touch screen: everything can be reached with the arrow keys, and holding **OK** on the big button talks.

**A model counts as supported only after a recorded test.** Nobody has tested a real handheld yet.

## The PTT button

*Settings → PTT button*, then press the button.

| Kind | Works with the screen off |
|---|---|
| Button on the screen | No |
| Broadcast, sent by the software of the maker | Usually |
| Key | Only with the **key service**, and only on devices that allow it. The app asks for it to be switched on in the accessibility settings. It sees keys, not the screen |
| Headset button | Depends on the device. Press to talk, press again to stop, because a headset cannot report that a button is held |

The app knows three pairs of broadcast names from public sources. If the button is not found, look for the names in the manual of the maker (a "PTT intent" or "broadcast") and enter them. Some devices have a setting that decides which app gets the button.

**Bluetooth headsets** play the voice, but the microphone of the phone is used.

**Android 14 and later:** after the phone starts, RADLINK shows a notification that has to be tapped once. Android does not let an app use the microphone before that.

## Checklist for a model

Do this with two devices in one group, over **mobile data**:

- [ ] The button is found, and *screen off: works* is shown
- [ ] Screen on: after the tone, the other side hears the first word completely
- [ ] Screen off, in a pocket, after 1 minute and after 1 hour: hearing and speaking
- [ ] Letting go ends the transmission at once
- [ ] Both press at the same time: one gets the busy tone
- [ ] Walk from Wi-Fi to mobile data: *Connected* again by itself
- [ ] A phone call: RADLINK is silent, and is back afterwards
- [ ] Headset, wired and Bluetooth
- [ ] Restart of the device
- [ ] Battery at the start and at the end of a shift

## Tested models

| Model | Android | Button | Screen off | Battery over a shift | App | Date, by |
|---|---|---|---|---|---|---|
| *none yet* | | | | | | |
