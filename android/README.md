# RoadPulse driver app (Android)

Drivers press **Start sharing** and the phone records the trip. It shares how fast traffic moves and how rough the road is, and keeps where they start and stop to itself.

<table>
<tr><th>Consent</th><th>Ready to share</th><th>Sharing a trip</th></tr>
<tr><td><img src="../docs/android-consent.png" width="250" alt="Consent"></td><td><img src="../docs/android-home.png" width="250" alt="Ready to share"></td><td><img src="../docs/android-recording.png" width="250" alt="Sharing a trip"></td></tr>
<tr><th>Trip moves like a motorbike</th><th>Walked off with sharing on</th><th></th></tr>
<tr><td><img src="../docs/android-vehicle-question.png" width="250" alt="Trip moves like a motorbike"></td><td><img src="../docs/android-walked-off.png" width="250" alt="Walked off with sharing on"></td><td></td></tr>
</table>

## What it does

- **Opt-in, one trip at a time.** Nothing is recorded until the driver presses Start, and only after they've agreed to a plain-language consent screen. There is no account. The phone gets a random install ID, and the driver can replace it with a new one at any time.
- **Privacy on the phone.** No fix within 300 m (straight line) of where the trip started is ever sent, even if the route comes back past it. Recent fixes are held back until the driver is 300 m past them along the road *and* 300 m away in a straight line. Fixes wait 2 minutes before they are batched, and when the trip ends any still waiting near the end point are dropped. Batches are marked `trimmed_on_device`, so the server doesn't trim again.
- **GPS** once a second, using Google's fused location where available and Android's own GPS otherwise (for phones without Play Services). One fix every 2 s is recorded. Mock locations are ignored in release builds.
- **Road roughness** from the accelerometer. The phone can sit at any angle: gravity is tracked to find "up", and vertical shaking is measured as RMS between recorded fixes.
- **Walking or cycling off.** People forget to stop sharing after a taxi ride. The accelerometer listens for footsteps (a steady up-and-down rhythm of 1.5–3 steps a second, which road vibration doesn't have), and Google's activity recognition is used too when the driver allows it (optional permission). After a minute on foot, or on a bicycle, below running or cycling speed, the trip ends and the screen says why. The walk itself is never sent: it falls in the last 300 m that stays on the phone. Each fix also tells the server whether footsteps were heard, so it can drop walking it receives from older clients or missed stops.
- **Vehicle check.** A car stays level in a turn, so the phone feels the turn as a sideways push equal to speed × turn rate (both from GPS). A motorbike leans into the turn and the push stays in line with the bike: the phone feels almost nothing sideways. "Sideways" is measured against the phone's own "up" learned while driving straight, so any phone position works as long as the phone doesn't move around. After 6 turns, if the trip clearly moves like a motorbike but a car was picked (or the other way round), or a "tricycle" holds over 70 km/h, the app asks the driver what they're on. The answer applies to the whole trip and becomes the default for the next one. The evidence (turns, lean ratio, whether the driver confirmed) goes to the server with each batch.
- **Battery.** After 2 minutes without moving, GPS slows to every 10 s and the accelerometer and wake lock are released. The trip ends by itself after 10 minutes parked (can be turned off, together with the walking stop).
- **Offline.** Batches are saved as files and uploaded by WorkManager when there's a connection, or on Wi-Fi only if the driver chooses. Up to 20 MB is kept; past that, the oldest batches are dropped.
- **Upload.** Gzipped protobuf (`proto/telemetry.proto`, the same file the server uses), delta-encoded. On 401 the app registers again; a batch the server rejects (400) is dropped so it can't block the queue.
- **No backups.** The install ID and queued trips are excluded from cloud backup and device transfer.

## Layout

| Module | What |
|---|---|
| `core/` | Plain Kotlin/JVM, no Android: privacy trimmer, trip recorder and batching, protobuf encoding (Wire), roughness meter, motion detector, footstep detector, on-foot monitor, lean detector and vehicle check, file queue, uploader (OkHttp). All logic lives here and is unit-tested. |
| `app/` | Android: foreground location service, sensors, WorkManager upload, Compose screens. |

Kotlin 2.5, Android Gradle Plugin 9.5, Gradle 9.9, compileSdk 37.2, minSdk 26 (Android 8.0) and up.

## Build and test

Needs JDK 17+ and the Android SDK (`local.properties` → `sdk.dir=...`).

```bash
cd android
./gradlew :core:test                 # trip logic (22 tests)
./gradlew :app:testDebugUnitTest     # the real service on the JVM with simulated GPS, plus screen rendering (Robolectric)
./gradlew :app:lintDebug
./gradlew :app:assembleDebug         # app/build/outputs/apk/debug/app-debug.apk
./gradlew :app:recordRoborazziDebug  # redraw the screenshots into app/screenshots/
```

Send a recorded trip to a running ingest server (see the main README for running the backend):

```bash
ROADPULSE_INGEST_URL=http://localhost:8080 ROADPULSE_TRACE=app/src/test/resources/accra.csv \
  ./gradlew :core:test --tests '*IngestE2ETest*' --rerun
```

## Servers

Debug builds point at `http://10.0.2.2:8080` (the computer running the emulator). The server address can be changed in the app's settings in debug builds. To build against another server:

```bash
./gradlew :app:assembleDebug -Proadpulse.ingestUrl=http://192.168.1.20:8080 -Proadpulse.mapUrl=http://192.168.1.20:8088
```

Debug builds allow plain HTTP; release builds allow HTTPS only. Release builds need a signing key, and `roadpulse.ingestUrl` / `roadpulse.mapUrl` set to the production servers.
