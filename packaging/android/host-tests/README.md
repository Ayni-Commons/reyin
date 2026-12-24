# Android host tests

Plain JVM tests of the Android host's Bluetooth logic, `../ReyinHost/Ble.kt`, against a fake
radio, of the radio's line of operations and its scans, `../ReyinHost/RadioLine.kt`
(`RadioLineTests.kt`), and of its files logic, `../ReyinHost/Transfer.kt` (`TransferTests.kt`: one answer per
request, copy in and out, discard of a document nobody waits for but never of one the person
chose to overwrite, the time limit), against fake
streams. No Android SDK, emulator or device is used: none of these files imports anything from
Android.

```sh
bash packaging/android/host-tests/test.sh
```

`test.sh` needs a JDK (`JAVA_HOME`, or the system default on macOS) and an installed Flutter SDK
(found on `PATH`, or set `FLUTTER_ROOT`). It copies the Gradle wrapper from Flutter's cache
(`bin/cache/artifacts/gradle_wrapper`), refuses it unless its SHA-256 is the one written in the
script (checked against Gradle's published wrapper checksums), and runs `./gradlew check`. The
copied `gradlew` and jar are not committed.

Run it after every change to `Ble.kt`, `RadioLine.kt`, `Transfer.kt`, `BarColour.kt` (which colours the system bars) or to this folder.

## What it fetches

Gradle 9.3.1 (the `-bin` distribution), checked by the wrapper against `distributionSha256Sum`
in `gradle/wrapper/gradle-wrapper.properties`. Gradle then resolves the artifacts below from Maven
Central and the Gradle plugin portal; each is checked against the SHA-256 in
`gradle/verification-metadata.xml`, so a changed artifact fails the build. Regenerate that file
only on a version change, with `bash test.sh --write-verification-metadata sha256`, and read the
difference before committing it. Entries for versions Gradle picks from a range (an unused tool
configuration of the Kotlin plugin asks for one) are removed by hand: the build never resolves
them, and a later release would otherwise change the file on every regeneration. After any
change to the file, run `GRADLE_USER_HOME=$(mktemp -d) bash test.sh` once: a warm Gradle cache
hides a missing entry, an empty one does not.

| Dependency | Version | Licence | Why |
|---|---|---|---|
| Kotlin Gradle plugin (`org.jetbrains.kotlin.jvm`) and its compiler, by JetBrains | 2.4.0 | Apache-2.0 | compiles `Ble.kt` and the tests; the version the Flutter example pins for this JDK |
| `kotlin-stdlib` | 2.4.0 | Apache-2.0 | the Kotlin standard library |
| `org.json:json` | 20250517 | Public Domain | test only: reads `crates/reyin-transport-ble/host-wire.json` with the same JSON API Android ships |

The plugin brings its own build-time helpers (gson, error-prone annotations, JetBrains
annotations, kotlinx-coroutines), all listed in the verification file. None of this reaches the
app: the Android build compiles `Ble.kt` with its own toolchain.

The tests do not use JUnit: it is under the Eclipse Public Licence, a copyleft licence this
repository does not take. `RunTests.kt` is a small runner instead: every public method of
`BleHostTests`, `TransferTests` and `RadioLineTests` whose name starts with `test` runs on a fresh
instance, and one failure fails the build.

## The tests and their iOS twins

`Ble.kt` is a port of `packaging/ios/ReyinHost/Ble.swift`. Each of the 20 iOS tests in
`packaging/ios/ReyinHostTests/BleHostTests.swift` has a Kotlin twin of the same name.

| iOS test (`BleHostTests.swift`) | Kotlin twin (`BleHostTests.kt`) |
|---|---|
| `testTheLimitsAreThePinnedOnes` | `testTheLimitsAreThePinnedOnes` |
| `testShortUUIDsAreExpandedAndJunkIsRefused` | `testShortUUIDsAreExpandedAndJunkIsRefused` |
| `testNothingTouchesTheRadioUntilBluetoothIsFirstAsked` | `testNothingTouchesTheRadioUntilBluetoothIsFirstAsked` |
| `testAnUnknownRadioWaitsAndThenAnswersWithItsState` | `testAnUnknownRadioWaitsAndThenAnswersWithItsState` |
| `testAScanAnswersWithBoundedCleanResultsWhenItsTimeIsUp` | `testAScanAnswersWithBoundedCleanResultsWhenItsTimeIsUp` (no reading is `null`, not 127) |
| `testBadScanRequestsAreRefused` | `testBadScanRequestsAreRefused` |
| `testConnectDiscoverSubscribeWriteReadAndMtu` | `testConnectDiscoverSubscribeWriteReadAndMtu` |
| `testTheOtherPinnedRequestsAreUnderstood` | `testTheOtherPinnedRequestsAreUnderstood` |
| `testAWriteWithoutResponseWaitsUntilTheRadioCanTakeIt` | `testAWriteWithoutResponseWaitsUntilTheRadioCanTakeIt` |
| `testADisconnectInTheMiddleOfAWriteFailsWhatIsOwedAndTellsRust` | `testADisconnectInTheMiddleOfAWriteFailsWhatIsOwedAndTellsRust` |
| `testALinkLostWhileConnectingIsAnsweredThroughTheConnect` | `testALinkLostWhileConnectingIsAnsweredThroughTheConnect` |
| `testCancellingStopsTheNativeWorkAndLateAnswersAreIgnored` | `testCancellingStopsTheNativeWorkAndLateAnswersAreIgnored` |
| `testACancelledWriteResetsTheLinkSoItsLateAnswerCannotMislead` | `testACancelledWriteResetsTheLinkSoItsLateAnswerCannotMislead` |
| `testADisconnectWhileConnectingFailsTheConnectAndCancelsTheAttempt` | `testADisconnectWhileConnectingFailsTheConnectAndCancelsTheAttempt` |
| `testALargeScanStaysUnderRustsReplyLimit` | `testALargeScanStaysUnderRustsReplyLimit` |
| `testLosingTheRadioFailsEveryOpenLinkAndTellsRustForEach` | `testLosingTheRadioFailsEveryOpenLinkAndTellsRustForEach` |
| `testAReconnectWaitsForTheOldLinksDisconnectEvent` | `testAReconnectWaitsForTheOldLinksDisconnectEvent` |
| `testAReconnectWaitingForTheOldLinkEndsWhenRustGivesUp` | `testAReconnectWaitingForTheOldLinkEndsWhenRustGivesUp` |
| `testHostileInputIsRefusedAndBounded` | `testHostileInputIsRefusedAndBounded` |
| `testAServiceTableLongerThanRustTakesIsAnErrorAndLimitsHold` | `testAServiceTableLongerThanRustTakesIsAnErrorAndLimitsHold` |

Eight more cover hostile or odd radio input that only the Kotlin side tests:

| Kotlin test | What it holds |
|---|---|
| `testNullAndEmptyNamesAndIdsAreHandled` | a null or empty name is left out; an empty id, or one over 128 bytes (also when it is short in characters), is dropped |
| `testANameIsCutAtCharactersNeverInsideOne` | a name is cut at 64 characters, never inside a surrogate pair |
| `testAdvertisedServicesThatAreNotUuidsAreDropped` | advertised services are made canonical, and a text that is not a UUID is dropped |
| `testAFloodOfAdvertsStaysBoundedAndKeepsTheFirstOnes` | 10,000 repeats of one peripheral and 50,000 new ones: one updated entry, 256 at most, under Rust's reply limit; an advert after the scan reaches nobody |
| `testRepeatedRadioEventsAnswerEachRequestOnce` | a repeated or late connect, service table, write or subscription event answers nothing a second time |
| `testEventsForAnEndedOrUnknownLinkAreIgnored` | every kind of event for an ended or unknown peripheral answers nothing, notifies nothing and ends nothing again |
| `testAFullWaitingLineIsAnsweredBusy` | the 17th request while the radio state is unknown is answered `busy` |
| `testOddNumbersInRequestsAreRefused` | fractional, text and negative numbers, a missing device or op are refused; a token past 32 bits works |

Three more cover what only Android does, with no iOS twin:

| Kotlin test | What it holds |
|---|---|
| `testACancelledRequestIsWithdrawnFromTheRadio` | a read, a subscription and a discovery Rust gave up on are taken off the radio's line |
| `testHighPriorityAsksTheRadioForTheFastConnection` | `high_priority` reaches the radio and is answered |
| `testAnOperationTheRadioRefusesAtOnceIsAnswered` | a subscription, read or write the radio refuses inside the call is answered at once; no read stays registered; a refused write without response ends the link and is answered `gone` |

`RadioLineTests.kt` tests `RadioLine.kt`, which has no iOS counterpart (CoreBluetooth queues
operations itself):

| Kotlin test | What it holds |
|---|---|
| `testOneOperationRunsAtATimeInArrivalOrder` | one operation at a time, in arrival order; a stray callback starts nothing |
| `testAWithdrawnOperationDoesNotStart` | a withdrawn waiting operation never starts; a running one cannot be withdrawn |
| `testARefusedStartFailsThatOperationAndTheNextGoesOn` | a refused start fails that operation only |
| `testAnOperationAddedWhileAFailureIsReportedWaitsItsTurn` | an operation added while a failure is reported runs next, in order |
| `testALateCallbackForAClosedLinkIsIgnored` | nothing starts or fails after the link ended |
| `testTheLineSaysWhenItBecomesIdle` | the idle signal (the "ready to write" event) comes once the line empties |
| `testACallbackOfAnotherOperationDoesNotFreeTheLine` | a second MTU answer while a write runs frees nothing |
| `testMoreThanFiveScanStartsInThirtySecondsAreRefused` | the sixth start within 30 seconds is refused; the window slides |
| `testASearchOfThreeRoundsIsOneScanStart` | the three rounds of a search share one start; three searches in 30 seconds are not refused |
| `testAKeptScanStopsSoonAndOnlyServesTheSameFilters` | a kept scan stops after 1 second, serves only the same filters, and stops at once when Bluetooth goes away |
| `testRequestsAreReadAsPlainValues` | `org.json` requests become plain maps, lists and values; JSON null is null |
| `testRepliesAreWrittenAsJson` | answers are written as JSON, a name with quotes and control characters included |

## Where Kotlin differs from Swift

- Threads: `BleHost` is confined to one thread (the Android main looper), by the caller; Swift
  gets the same from `@MainActor`. The host posts every request, cancel, timer and radio event
  there.
- Numbers in requests must be whole JSON numbers (`Int` or `Long` from `org.json`) and not
  negative; Swift's `NSNumber` would also take a fraction and cut it.
- No RSSI reading is `null` (Swift: CoreBluetooth's 127).
- Names are cut at 64 Unicode code points; Swift cuts at 64 grapheme clusters. Rust cleans and
  cuts names again either way.
- Advertised service texts are made canonical and a non-UUID is dropped; Swift passes them on.
- `BleRadio` has two calls of its own: `requestHighPriority` (the fast connection interval) and
  `withdraw` (a cancelled request leaves the radio's line before it starts); `BleHost.cancel` calls
  `withdraw`. CoreBluetooth has neither.
- `BleHost` records each request before it calls the radio, because Android's radio may answer a
  start the platform refused inside the call; and a write without response is answered sent only
  if its link is still up after the call. On iOS no answer comes inside the call.
