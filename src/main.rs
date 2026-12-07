use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use t501_driver::{
    Action, CompiledConfig, REPORT_LEN, Report, SoftKeyTrigger, X_MAX, Y_MAX, decode_report,
    key_transitions, load_config,
};
use evdev::{
    AbsInfo, AbsoluteAxisType, AttributeSet, EventType, InputEvent, Key, PropType,
    RelativeAxisType, UinputAbsSetup, uinput::VirtualDevice, uinput::VirtualDeviceBuilder,
};

const IF1_PATH: &str = concat!(
    "/dev/input/by-id/",
    "usb-SZ_PENG_YI_LTD.__T501__Driver_Inside_Tablet_Internal_CDROM__001-if01-hidraw"
);
const IF2_PATH: &str = concat!(
    "/dev/input/by-id/",
    "usb-SZ_PENG_YI_LTD.__T501__Driver_Inside_Tablet_Internal_CDROM__001-if02-hidraw"
);
const BTN_RIGHT_CODE: u16 = Key::BTN_RIGHT.code();
const POLL_TIMEOUT_MS: i32 = 100;
const STALE_REPORT_TIMEOUT: Duration = Duration::from_millis(500);

static SHOULD_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_: libc::c_int) {
    SHOULD_STOP.store(true, Ordering::Relaxed);
}

fn main() {
    if let Err(error) = run() {
        eprintln!("t501-driver: {error}");
        std::process::exit(1);
    }
}

fn run() -> io::Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to run as root; use the systemd user service",
        ));
    }

    install_signal_handlers()?;
    let config = load_config()?;
    let if1 = open_hidraw(IF1_PATH, false)?;
    let if2 = open_hidraw(IF2_PATH, true)?;
    switch_to_full_area(&if2)?;
    eprintln!("t501-driver: full-area mode enabled; reading HID reports");

    let mut output = OutputDevices::create(&config)?;
    let result = event_loop(&if1, &if2, &config, &mut output);
    output.release_all();
    result
}

fn install_signal_handlers() -> io::Result<()> {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let previous = unsafe {
            libc::signal(signal, handle_signal as *const () as libc::sighandler_t)
        };
        if previous == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn open_hidraw(path: &str, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(write).custom_flags(libc::O_NONBLOCK);
    options
        .open(path)
        .map_err(|error| io::Error::new(error.kind(), format!("opening {path}: {error}")))
}

fn switch_to_full_area(if2: &File) -> io::Result<()> {
    const REPORTS: [[u8; 8]; 4] = [
        [0x08, 0x04, 0x1d, 0x01, 0xff, 0xff, 0x06, 0x2e],
        [0x08, 0x03, 0x00, 0xff, 0xf0, 0x00, 0xff, 0xf0],
        [0x08, 0x06, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00],
        [0x08, 0x03, 0x00, 0xff, 0xf0, 0x00, 0xff, 0xf0],
    ];
    let request = ((3_u64 << 30)
        | ((REPORTS[0].len() as u64) << 16)
        | (u64::from(b'H') << 8)
        | 0x06) as libc::c_ulong;

    for (index, report) in REPORTS.iter().enumerate() {
        let mut data = *report;
        let result = unsafe {
            libc::ioctl(
                if2.as_raw_fd(),
                request,
                data.as_mut_ptr().cast::<libc::c_void>(),
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "sending full-area feature report {}/{}: {}",
                    index + 1,
                    REPORTS.len(),
                    error
                ),
            ));
        }
    }
    Ok(())
}

struct OutputDevices {
    pen: VirtualDevice,
    keyboard: VirtualDevice,
    mouse: VirtualDevice,
    held_keys: BTreeSet<u16>,
    pen_in_range: bool,
    pen_touch: bool,
    stylus1: bool,
    stylus2: bool,
    right_click: bool,
    soft_key_trigger: SoftKeyTrigger,
    current_buttons: u16,
}

impl OutputDevices {
    fn create(config: &CompiledConfig) -> io::Result<Self> {
        let mut pen_keys = AttributeSet::<Key>::new();
        for key in [
            Key::BTN_TOOL_PEN,
            Key::BTN_TOUCH,
            Key::BTN_STYLUS,
            Key::BTN_STYLUS2,
        ] {
            pen_keys.insert(key);
        }
        let mut pointer_property = AttributeSet::<PropType>::new();
        pointer_property.insert(PropType(0));
        let pen = VirtualDeviceBuilder::new()?
            .name(&"T501 Pen")
            .with_keys(&pen_keys)?
            .with_properties(&pointer_property)?
            .with_absolute_axis(&UinputAbsSetup::new(
                AbsoluteAxisType::ABS_X,
                AbsInfo::new(0, 0, i32::from(X_MAX), 0, 0, 33),
            ))?
            .with_absolute_axis(&UinputAbsSetup::new(
                AbsoluteAxisType::ABS_Y,
                AbsInfo::new(0, 0, i32::from(Y_MAX), 0, 0, 56),
            ))?
            .with_absolute_axis(&UinputAbsSetup::new(
                AbsoluteAxisType::ABS_PRESSURE,
                AbsInfo::new(0, 0, i32::from(t501_driver::PRESSURE_MAX), 0, 0, 0),
            ))?
            .build()?;

        let mut keyboard_keys = AttributeSet::<Key>::new();
        for action in config.buttons.values().chain(config.soft_keys.iter()) {
            if let Action::Keys(keys) = action {
                for key in keys {
                    keyboard_keys.insert(Key::new(*key));
                }
            }
        }
        let keyboard = VirtualDeviceBuilder::new()?
            .name(&"T501 Pad")
            .with_keys(&keyboard_keys)?
            .build()?;

        let mut mouse_keys = AttributeSet::<Key>::new();
        mouse_keys.insert(Key::new(BTN_RIGHT_CODE));
        let mut relative_axes = AttributeSet::<RelativeAxisType>::new();
        relative_axes.insert(RelativeAxisType::REL_WHEEL);
        let mouse = VirtualDeviceBuilder::new()?
            .name(&"T501 Pad Mouse")
            .with_keys(&mouse_keys)?
            .with_relative_axes(&relative_axes)?
            .build()?;

        Ok(Self {
            pen,
            keyboard,
            mouse,
            held_keys: BTreeSet::new(),
            pen_in_range: false,
            pen_touch: false,
            stylus1: false,
            stylus2: false,
            right_click: false,
            soft_key_trigger: SoftKeyTrigger::default(),
            current_buttons: 0,
        })
    }

    fn process(&mut self, report: Report, config: &CompiledConfig) -> io::Result<()> {
        self.update_pad_buttons(report.pressed_buttons, config)?;

        let touch = report.touching();
        if let Some(index) = self.soft_key_trigger.update(touch, report.x, report.y) {
            self.emit_tap(&config.soft_keys[index])?;
        }

        if report.in_range() && report.y < t501_driver::SOFT_KEY_Y_MIN {
            self.emit_pen_sample(report)
        } else {
            self.release_pen()
        }
    }

    fn update_pad_buttons(&mut self, next_mask: u16, config: &CompiledConfig) -> io::Result<()> {
        let rising = next_mask & !self.current_buttons;
        for (bit, action) in &config.buttons {
            if rising & bit != 0 {
                if let Action::Wheel(delta) = action {
                    self.mouse.emit(&[InputEvent::new(
                        EventType::RELATIVE,
                        RelativeAxisType::REL_WHEEL.0,
                        *delta,
                    )])?;
                }
            }
        }

        let mut wanted_keys = BTreeSet::new();
        let mut wanted_right_click = false;
        for (bit, action) in &config.buttons {
            if next_mask & bit == 0 {
                continue;
            }
            match action {
                Action::Keys(keys) => wanted_keys.extend(keys.iter().copied()),
                Action::RightClick => wanted_right_click = true,
                Action::None | Action::Wheel(_) => {}
            }
        }

        let (released, pressed) = key_transitions(&self.held_keys, &wanted_keys);
        let mut events = released
            .iter()
            .map(|key| key_event(*key, 0))
            .collect::<Vec<_>>();
        events.extend(pressed.iter().map(|key| key_event(*key, 1)));
        if !events.is_empty() {
            self.keyboard.emit(&events)?;
        }
        self.held_keys = wanted_keys;
        self.set_mouse_button(wanted_right_click)?;
        self.current_buttons = next_mask;
        Ok(())
    }

    fn emit_pen_sample(&mut self, report: Report) -> io::Result<()> {
        let (stylus1, stylus2) = report.stylus_buttons();
        let touching = report.touching();
        let pressure = if touching { report.pressure() } else { 0 };
        let mut events = vec![
            InputEvent::new(EventType::ABSOLUTE, AbsoluteAxisType::ABS_X.0, i32::from(report.x)),
            InputEvent::new(
                EventType::ABSOLUTE,
                AbsoluteAxisType::ABS_Y.0,
                i32::from(report.y.min(Y_MAX)),
            ),
            InputEvent::new(
                EventType::ABSOLUTE,
                AbsoluteAxisType::ABS_PRESSURE.0,
                i32::from(pressure),
            ),
        ];
        append_key_change(&mut events, Key::BTN_TOOL_PEN.code(), self.pen_in_range, true);
        append_key_change(&mut events, Key::BTN_TOUCH.code(), self.pen_touch, touching);
        append_key_change(&mut events, Key::BTN_STYLUS.code(), self.stylus1, stylus1);
        append_key_change(&mut events, Key::BTN_STYLUS2.code(), self.stylus2, stylus2);
        self.pen.emit(&events)?;
        self.pen_in_range = true;
        self.pen_touch = touching;
        self.stylus1 = stylus1;
        self.stylus2 = stylus2;
        Ok(())
    }

    fn emit_tap(&mut self, action: &Action) -> io::Result<()> {
        match action {
            Action::Keys(keys) if !keys.is_empty() => {
                let wanted = keys.iter().copied().collect::<BTreeSet<_>>();
                let (_, pressed) = key_transitions(&BTreeSet::new(), &wanted);
                let presses = pressed.iter().map(|key| key_event(*key, 1)).collect::<Vec<_>>();
                self.keyboard.emit(&presses)?;
                let (released, _) = key_transitions(&wanted, &BTreeSet::new());
                let releases = released.iter().map(|key| key_event(*key, 0)).collect::<Vec<_>>();
                self.keyboard.emit(&releases)?;
            }
            Action::Wheel(delta) => self.mouse.emit(&[InputEvent::new(
                EventType::RELATIVE,
                RelativeAxisType::REL_WHEEL.0,
                *delta,
            )])?,
            Action::RightClick => {
                self.mouse
                    .emit(&[key_event(BTN_RIGHT_CODE, 1)])?;
                self.mouse
                    .emit(&[key_event(BTN_RIGHT_CODE, 0)])?;
            }
            Action::None | Action::Keys(_) => {}
        }
        Ok(())
    }

    fn set_mouse_button(&mut self, down: bool) -> io::Result<()> {
        if down != self.right_click {
            self.mouse.emit(&[key_event(BTN_RIGHT_CODE, i32::from(down))])?;
            self.right_click = down;
        }
        Ok(())
    }

    fn release_pen(&mut self) -> io::Result<()> {
        if !self.pen_in_range && !self.pen_touch && !self.stylus1 && !self.stylus2 {
            return Ok(());
        }
        let mut events = vec![InputEvent::new(
            EventType::ABSOLUTE,
            AbsoluteAxisType::ABS_PRESSURE.0,
            0,
        )];
        append_key_change(&mut events, Key::BTN_TOOL_PEN.code(), self.pen_in_range, false);
        append_key_change(&mut events, Key::BTN_TOUCH.code(), self.pen_touch, false);
        append_key_change(&mut events, Key::BTN_STYLUS.code(), self.stylus1, false);
        append_key_change(&mut events, Key::BTN_STYLUS2.code(), self.stylus2, false);
        self.pen.emit(&events)?;
        self.pen_in_range = false;
        self.pen_touch = false;
        self.stylus1 = false;
        self.stylus2 = false;
        Ok(())
    }

    fn release_all(&mut self) {
        if !self.held_keys.is_empty() {
            let (released, _) = key_transitions(&self.held_keys, &BTreeSet::new());
            let events = released.iter().map(|key| key_event(*key, 0)).collect::<Vec<_>>();
            if let Err(error) = self.keyboard.emit(&events) {
                eprintln!("t501-driver: releasing pad keys during shutdown: {error}");
            }
            self.held_keys.clear();
        }
        if let Err(error) = self.set_mouse_button(false) {
            eprintln!("t501-driver: releasing mouse button during shutdown: {error}");
        }
        self.current_buttons = 0;
        self.soft_key_trigger = SoftKeyTrigger::default();
        if let Err(error) = self.release_pen() {
            eprintln!("t501-driver: releasing pen state during shutdown: {error}");
        }
    }

    fn has_active_state(&self) -> bool {
        self.pen_in_range
            || self.pen_touch
            || self.stylus1
            || self.stylus2
            || self.right_click
            || self.current_buttons != 0
            || !self.held_keys.is_empty()
    }
}

fn key_event(code: u16, value: i32) -> InputEvent {
    InputEvent::new(EventType::KEY, code, value)
}

fn append_key_change(events: &mut Vec<InputEvent>, code: u16, previous: bool, next: bool) {
    if previous != next {
        events.push(key_event(code, i32::from(next)));
    }
}

fn event_loop(
    if1: &File,
    if2: &File,
    config: &CompiledConfig,
    output: &mut OutputDevices,
) -> io::Result<()> {
    let mut descriptors = [
        libc::pollfd {
            fd: if1.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: if2.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut buffer = [0_u8; REPORT_LEN];
    let mut last_report = Instant::now();

    while !SHOULD_STOP.load(Ordering::Relaxed) {
        let result = unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as libc::nfds_t,
                POLL_TIMEOUT_MS,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if last_report.elapsed() >= STALE_REPORT_TIMEOUT && output.has_active_state() {
            eprintln!("t501-driver: HID reports stalled; releasing virtual inputs");
            output.release_all();
        }

        for (index, descriptor) in descriptors.iter_mut().enumerate() {
            if descriptor.revents == 0 {
                continue;
            }
            if descriptor.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                eprintln!("t501-driver: tablet unplugged");
                return Ok(());
            }

            let device = if index == 0 { if1 } else { if2 };
            match read_report(device, &mut buffer) {
                Ok(0) => {
                    eprintln!("t501-driver: tablet hidraw returned EOF");
                    return Ok(());
                }
                Ok(length) if index == 0 => {
                    last_report = Instant::now();
                    if let Some(report) = decode_report(&buffer[..length]) {
                        output.process(report, config)?;
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) if is_unplug_error(&error) => {
                    eprintln!("t501-driver: tablet unplugged");
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
            descriptor.revents = 0;
        }
    }

    Ok(())
}

fn read_report(device: &File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut device = device;
    device.read(buffer)
}

fn is_unplug_error(error: &io::Error) -> bool {
    match error.raw_os_error() {
        Some(code) => code == libc::ENODEV || code == libc::EIO || code == libc::ENXIO,
        None => false,
    }
}
