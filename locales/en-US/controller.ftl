# Controller pages: overview, sticks, triggers, lighting, audio, device info, and shared enum labels

# Shared page controls
ctrl-slider-reset-tooltip = Double-click to reset
ctrl-output-processed = Processed
ctrl-output-raw = Raw

# Shared enum labels
enum-led-high = High
enum-led-medium = Medium
enum-led-low = Low

enum-bt-audio-auto = Auto
enum-bt-audio-speaker = Built-in speaker
enum-bt-audio-headphones = Headset jack

enum-bt-mic-auto = Auto
enum-bt-mic-internal = Built-in mic
enum-bt-mic-headset = Headset jack

enum-trigger-off = Off
enum-trigger-soft = Soft
enum-trigger-rigid = Rigid
enum-trigger-weapon = Weapon
enum-trigger-bow = Bow
enum-trigger-slope = Slope
enum-trigger-pulse = Pulse
enum-trigger-machine = Machine
enum-trigger-galloping = Galloping
enum-trigger-custom = Custom

enum-trigger-desc-off = No motorized resistance
enum-trigger-desc-soft = Light continuous spring tension
enum-trigger-desc-rigid = Firm continuous spring tension
enum-trigger-desc-weapon = Crisp snap-break wall halfway down
enum-trigger-desc-bow = Progressive draw tension with string snap-back
enum-trigger-desc-slope = Smoothly ramping resistance across travel
enum-trigger-desc-pulse = Rapid rhythmic vibration feedback
enum-trigger-desc-machine = Dual-amplitude automatic weapon cycling
enum-trigger-desc-galloping = Rhythmic dual-pulse galloping cadence
enum-trigger-desc-custom = Custom adaptive trigger parameters

enum-custom-trig-feedback = Feedback
enum-custom-trig-weapon = Weapon
enum-custom-trig-bow = Bow
enum-custom-trig-slope = Slope
enum-custom-trig-vibration = Vibration
enum-custom-trig-machine = Machine
enum-custom-trig-galloping = Galloping

enum-dz-radial = Radial
enum-dz-axial = Axial
enum-dz-passthrough = Passthrough

enum-curve-linear = Linear
enum-curve-quadratic = Quadratic
enum-curve-cubic = Cubic
enum-curve-aggressive = Aggressive

enum-lb-static = Static
enum-lb-breathing = Breathing
enum-lb-rainbow = Rainbow
enum-lb-battery = Battery
enum-lb-trigger = Trigger
enum-lb-rumble = Rumble

enum-mic-led-native = Native
enum-mic-led-off = Off
enum-mic-led-solid = Solid
enum-mic-led-pulse = Pulse

enum-gyro-off = Off
enum-gyro-always = Always On
enum-gyro-hold-l2 = Hold L2
enum-gyro-hold-r2 = Hold R2
enum-gyro-hold-l1 = Hold L1
enum-gyro-hold-r1 = Hold R1
enum-gyro-touchpad = Touchpad

enum-gyro-out-mouse = Mouse
enum-gyro-out-right-stick = Right Stick

# Overview page
overview-title = Overview
overview-subtitle = Quick access to adaptive triggers, lightbar, touchpad, and gyro controls
overview-reset-overrides = Reset overrides
overview-reset-overrides-tip = Leave adaptive triggers and lightbar untouched
overview-triggers-card = Adaptive triggers & haptics
overview-triggers-link = Triggers →
overview-l2-trigger = L2 trigger
overview-r2-trigger = R2 trigger
overview-native-resistance-hint = Native resistance — pick a preset to enable override
overview-trigger-deadzone = Trigger deadzone
overview-hair-trigger = Hair trigger
overview-hair-trigger-active = Full pull reached at { $percent }% travel
overview-hair-trigger-full = Full trigger travel required (100%)
overview-l2-pull = L2 pull
overview-r2-pull = R2 pull
overview-motors = Motors
overview-lighting-card = Lightbar, touchpad & gyro
overview-lighting-link = Lighting →
overview-lightbar-color = Lightbar color
overview-lightbar-native = Native
overview-hue-deg = Hue { $deg }°
overview-effect-mode = Effect mode
overview-touchpad-mouse = Touchpad mouse
overview-touchpad-mouse-desc = Use the touchpad as a desktop pointer
overview-gyro-aim = Gyro aim
overview-motion-link = Motion →
overview-gyro-active-mode = Active mode: { $mode }
overview-gyro-inactive-desc = Hold L2 to aim with controller motion

# Sticks page
sticks-title = Sticks & response curves
sticks-subtitle = Teal: inner deadzone · Silver: anti-deadzone · Green: outer saturation
sticks-swap-lr = Swap L/R sticks
sticks-left-title = Left thumbstick
sticks-right-title = Right thumbstick
sticks-copy-l-to-r = Copy L → R
sticks-inner-dz = Inner deadzone
sticks-outer-dz = Outer deadzone
sticks-anti-dz = Anti-deadzone
sticks-dz-shape = Deadzone shape
sticks-response-curve = Response curve
sticks-axis-inversion = Axis inversion
sticks-invert-x = Invert X
sticks-invert-y = Invert Y

# Triggers page
triggers-title = Triggers & haptics
triggers-travel-card = Trigger travel & thresholds
triggers-native-label = Native
triggers-adaptive-card = Adaptive trigger actuators
triggers-left-l2 = Left trigger (L2)
triggers-right-r2 = Right trigger (R2)
triggers-native-l2-desc = Using native L2 resistance (enable override to apply preset)
triggers-native-r2-desc = Using native R2 resistance (enable override to apply preset)
triggers-custom-params = { $side } custom parameters
triggers-actuator-mode = Actuator mode
triggers-start-zone = Start zone
triggers-end-zone = End zone
triggers-strength = Strength
triggers-frequency = Frequency
triggers-tuning-card = Hair trigger & rumble motors
triggers-separate-l2-r2 = Separate L2 & R2
triggers-l2-dz = L2 deadzone
triggers-r2-dz = R2 deadzone
triggers-hair-cap = Hair trigger cap
triggers-l2-hair-cap = L2 hair cap
triggers-r2-hair-cap = R2 hair cap
triggers-rumble-feedback = Rumble feedback
triggers-rumble-feedback-desc = Enable standard in-game controller vibration
triggers-rumble-intensity = Rumble intensity
triggers-test-motors = Test motors
triggers-motor-left = Left
triggers-motor-right = Right
triggers-motor-both = Both
triggers-large-motor = Large motor
triggers-small-motor = Small motor

# Lighting page
lighting-title = Lighting & player LEDs
lighting-subtitle = Customize lightbar color, animations, player bar indicators, and power-saving dimming
lighting-card-title = Lightbar color
lighting-hue = Hue
lighting-presets = Presets
lighting-active-output = Active output
lighting-native-default = Native / game default
lighting-effect-active = { $mode } effect active
lighting-lightbar-off = Lightbar off
lighting-copy-hex-tip = Copy hex color to clipboard
lighting-copied-hex = Copied { $hex }
lighting-brightness = Brightness
lighting-anim-speed = Animation speed
lighting-leds-card = Player, mute & power LEDs
lighting-leds-desc = 5-LED bar pattern beneath the touchpad
lighting-leds-all-off = All off
lighting-leds-player = Player { $num }
lighting-led-brightness = LED brightness
lighting-mic-mute-led = Mic mute LED
lighting-low-batt-flash = Low-battery flash
lighting-low-batt-flash-desc = Pulse red lightbar below threshold
lighting-alert-threshold = Alert threshold
lighting-idle-dim = Idle dim timeout

# Audio page
audio-title = Audio & mic
audio-mic-gain = Microphone gain
audio-speaker-volume = Speaker volume
audio-haptics-intensity = Haptics intensity
audio-mic-hint-muted = Muted on controller — press the mute button to unmute.
audio-mic-hint-headset = 3.5 mm headset microphone detected.
audio-mic-hint-auto = Opens automatically when an app records from the DualSense microphone.
audio-mic-hint-linux-conflict = Bluetooth mic paused: the Linux controller driver treats audio as mute-button presses. Use USB for the microphone.
audio-mic-hint-enable-vmic = Enable the virtual microphone to see its input level.
audio-mic-hint-enable-cloak = Enable controller cloaking to use the Bluetooth microphone.
audio-mic-hint-start-test = Start a mic test or select the DualSense microphone in your recording app.
audio-mic-test-start = Test microphone
audio-mic-test-stop = Stop mic test
audio-unavailable-macos = Unavailable on macOS
audio-driver-required = Virtual audio driver required
audio-cloak-recommended = Cloaking recommended
audio-enable-cloaking = Enable cloaking
audio-enable-speaker = Enable DualSense speaker
audio-output-route = Output route
audio-speaker-output = Speaker output
audio-test-chime = Test chime
audio-enable-mic = Enable DualSense microphone
audio-input-route = Input route
audio-mic-input = Microphone input
audio-bt-haptics-card = Bluetooth HD haptics
audio-test-haptics = Test HD haptics
audio-a2h-title = Audio-to-Haptics
audio-a2h-desc = Vibrate the controller in sync with PC bass and sound effects (replaces standard game rumble)
audio-haptics-output = Haptics output

# Device info page
devinfo-title = Device info
devinfo-subtitle = Controller firmware, hardware identifiers, and supported features
devinfo-unavailable = Unavailable
devinfo-batt-full = Full
devinfo-batt-discharging = Discharging
devinfo-batt-error = Temp/Volt Err
devinfo-jack-in = Jack In
devinfo-no-jack = No Jack
devinfo-mic-muted = Mic Muted
devinfo-mic-ready = Mic Ready
devinfo-mic-internal = Internal Mic
devinfo-hw-card = Hardware diagnostics
devinfo-copy-info = Copy info
devinfo-copied-notice = Device info copied to clipboard
devinfo-kv-model = Controller Model
devinfo-kv-vidpid = VID : PID
devinfo-kv-mac = MAC Address
devinfo-kv-transport = Transport
devinfo-kv-firmware = Firmware Version
devinfo-kv-fw-build = Firmware Build
devinfo-kv-hardware = Hardware Version
devinfo-kv-battery = Battery
devinfo-kv-polling = Polling Rate
devinfo-kv-conn-time = Connection Time
devinfo-kv-idle-time = Idle Time
devinfo-kv-audio-mic = Audio / Mic
devinfo-cap-triggers = Adaptive Triggers
devinfo-cap-haptics = Haptic Feedback
devinfo-cap-lightbar = Lightbar RGB
devinfo-cap-player-leds = Player Indicator LEDs
devinfo-cap-mic-led = Mic Mute LED
devinfo-cap-touchpad = Touchpad
devinfo-cap-imu = Motion IMU
devinfo-cap-rumble = Dual Rumble Motors
devinfo-bt-power-card = Bluetooth power
devinfo-bt-disconnect-btn = Disconnect Bluetooth
devinfo-bt-disconnected-notice = Bluetooth controller disconnected
devinfo-bt-disconnect-failed = Bluetooth disconnect failed: { $err }
devinfo-bt-auto-disconnect = Bluetooth auto-disconnect
devinfo-bt-auto-disconnect-desc = Drop Bluetooth after inactivity so the controller powers off
devinfo-inactivity-timeout = Inactivity timeout
devinfo-timeout-mins = { $mins } min
devinfo-caps-card = Supported device features

# Motion & button remap page
motion-title = Motion & button remap
motion-subtitle = Tune gyro aiming, touchpad mouse, Flick Stick, button remapping, macros, and turbo
motion-tab-gyro = Gyro & Touchpad
motion-tab-remap = Button Remap
motion-tab-remap-count = Button Remap ({ $count })

motion-gyro-card = Gyro aiming & IMU
motion-gyro-mode = Activation mode
motion-gyro-mode-desc = Choose when controller motion drives aim
motion-gyro-output = Map gyro to
motion-gyro-output-desc = Route gyro deltas to desktop mouse or virtual right stick
motion-gyro-sens = Gyro sensitivity
motion-gyro-dz = Gyro deadzone
motion-gyro-axes = Axes & inversion
motion-gyro-axes-desc = Select yaw/roll steering axes and optional inversion
motion-gyro-yaw = Yaw
motion-gyro-roll = Roll

motion-tp-card = Touchpad mouse
motion-tp-desc = Use the touchpad as a precision desktop trackpad
motion-tp-sens = Pointer sensitivity
motion-tp-gestures = Gestures
motion-tp-scroll = 2-finger scroll
motion-tp-tap = Tap to click
motion-tp-split = Split L/R click

motion-fs-card = Flick Stick (right stick)
motion-fs-desc = Snap-turn camera to stick angle & sweep smoothly via mouse (centers virtual R-stick)
motion-fs-warn-mouse = Gyro is not mapped to Mouse — Flick Stick only turns horizontally; map gyro to Mouse for vertical aiming.
motion-fs-warn-off = Gyro aim is Off — Flick Stick only turns horizontally; enable Gyro (Always On) for vertical aiming.
motion-fs-turn-counts = 360° turn counts
motion-fs-flick-speed = Flick speed
motion-fs-speed-snappy = Snappy (40ms)
motion-fs-speed-fast = Fast (80ms)
motion-fs-speed-smooth = Smooth (130ms)
motion-fs-threshold = Engage threshold

motion-remap-card = Interactive button remapping
motion-remap-default-badge = 1:1 default
motion-remap-custom-badge = { $count } customized
motion-remap-reset-all = Reset all
motion-remap-hint = Click a label or button on the controller diagram to edit its gamepad output, hotkey, media key, or macro. Live presses highlight in green.

motion-turbo-card = Turbo & hardware
motion-turbo-label = Turbo
motion-turbo-target = Target button
motion-turbo-target-desc = Pulse the selected button at a fixed rate while held
motion-turbo-listen = Press to select
motion-turbo-listening = Press a button…
motion-turbo-tip-listening = Press a button on your controller, or click / press Esc to cancel
motion-turbo-tip-ready = Press the button you want on your controller
motion-turbo-tip-disconnected = Connect a controller to select a button by pressing it
motion-turbo-rate = Pulse rate
motion-turbo-rate-desc = Repetition frequency sent to the virtual controller
motion-turbo-emu-warn = Enable Xbox 360, DualShock 4, or DualSense emulation for games to receive Turbo pulses.

motion-inspector-title = Binding inspector — { $button }
motion-inspector-reset-btn = Reset button
motion-inspector-swap = Swap with { $button }
motion-inspector-disabled-off = Disabled (Off)
motion-inspector-record-hk = Record hotkey
motion-inspector-mode-hold = Mode: Hold
motion-inspector-mode-tap = Mode: Tap
motion-inspector-test = Test
motion-inspector-clear-action = Clear action
motion-inspector-macro-empty = No macro steps — click + Record step to chain keys
motion-inspector-macro-add = + Record step
motion-inspector-macro-undo = Undo step
motion-inspector-gamepad-out = Gamepad output
motion-inspector-out-native = Passes through as its native button
motion-inspector-out-disabled = Disabled on the virtual controller
motion-inspector-out-remapped = Remapped to { $button }
motion-inspector-kb-section = Keyboard, media & macro action
motion-inspector-quick-hk = Quick hotkeys (Discord mute/deafen, F13–F16, capture, modifiers)
motion-inspector-media-keys = Media keys
motion-inspector-macro-seq = Macro sequence

# Hair-trigger full step, response curve legend, 3D gyro stage, and recording notices
triggers-hair-full = Full
sticks-curve-in-out = In → Out

gyro-stage-live-orientation = Live orientation
gyro-stage-recenter = Recenter
gyro-stage-pitch = Pitch
gyro-stage-yaw = Yaw
gyro-stage-roll = Roll
gyro-stage-rotation-rate = Rotation rate
gyro-stage-gravity = Gravity
gyro-stage-hint = Recenter zeroes yaw and re-levels. Rest the controller briefly to re-learn gyro drift.
gyro-stage-connect-hint = Connect a DualShock 4 or DualSense over USB or Bluetooth

notice-connect-first = Connect a controller first
notice-controller-disconnected = Controller disconnected
notice-turbo-set = Turbo button set to { $button }
notice-button-selection-cancelled = Button selection cancelled
notice-hotkey-cancelled = Hotkey recording cancelled
notice-hotkey-bound = Bound { $button } → { $combo }
notice-macro-step-added = Added macro step { $step }: { $combo } to { $button }
notice-macro-full = Macro is full (max 8 steps)
notice-config-save-failed = Failed to save config: { $err }

overview-select-zone = Select a zone to configure
sticks-live-readout = In { $raw }% · Out { $output }%
sticks-live-test = Move stick to test
media-volume-up = Vol +
media-volume-down = Vol -
media-mute = Mute
media-play-pause = Play/Pause
media-next-track = Next
media-prev-track = Prev
motion-binding-hold = { $combo } (Hold)
motion-binding-macro-empty = Macro (empty)
motion-binding-macro-single = Macro: { $combo }
motion-binding-macro-count = Macro ({ $count } steps)
remap-button-cross = Cross
remap-button-circle = Circle
remap-button-square = Square
remap-button-triangle = Triangle
remap-button-options = Options
remap-button-create = Create
remap-button-mic-mute = Mic Mute
remap-button-dpad-up = D-Up
remap-button-dpad-down = D-Down
remap-button-dpad-left = D-Left
remap-button-dpad-right = D-Right
remap-button-paddle-left = Paddle L
remap-button-paddle-right = Paddle R
