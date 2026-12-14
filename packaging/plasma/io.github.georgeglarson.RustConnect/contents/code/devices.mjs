// What the widget shows of the devices, from the D-Bus interface that
// KDE Connect and Rust Connect have. Run by tests/ui/plasma-widget.test.mjs.
//
// `call(path, interface, method, arguments, signature)` promises the answer,
// as `plain` has it.

export const SERVICE = 'org.kde.kdeconnect';
export const ROOT = '/modules/kdeconnect';
export const DAEMON = 'org.kde.kdeconnect.daemon';
export const DEVICE = 'org.kde.kdeconnect.device';
const PROPERTIES = 'org.freedesktop.DBus.Properties';

/// The interfaces whose properties or signals matter, by plugin.
const READ = ['battery', 'clipboard', 'connectivity_report', 'remotecommands', 'remotekeyboard', 'virtualmonitor'];

/// A path has letters, digits and underscores only.
export const pathOf = (id) => `${ROOT}/devices/${id.replace(/[^A-Za-z0-9]/g, '_')}`;
export const partOf = (id, plugin) => `${pathOf(id)}/${plugin}`;

/// What Plasma makes of an answer, as data of our own: its lists are gone
/// with the answer, and most single values are in an object with a `value`.
export function plain(answer) {
    const bare = (given) => {
        if (Array.isArray(given)) return given.map(bare);
        if (given === null || typeof given !== 'object') return given;
        const names = Object.keys(given);
        if (names.length === 1 && names[0] === 'value') return bare(given.value);
        return names.reduce((all, name) => Object.assign(all, { [name]: bare(given[name]) }), {});
    };
    return answer === undefined ? undefined : bare(JSON.parse(JSON.stringify(answer)));
}

/// A list of bytes as the text they are.
function text(bytes) {
    const hex = (bytes ?? []).map((byte) => `%${(byte < 16 ? '0' : '') + byte.toString(16)}`);
    return decodeURIComponent(hex.join(''));
}

function parsed(json, otherwise) {
    try {
        return JSON.parse(typeof json === 'string' ? json : text(json)) ?? otherwise;
    } catch (_) {
        return otherwise;
    }
}

function commandsOf(of) {
    const known = parsed(of.commands, {});
    return Object.keys(known).map((key) => ({
        key,
        name: String(known[key].name ?? ''),
        command: String(known[key].command ?? ''),
    })).sort((a, b) => a.name.localeCompare(b.name));
}

function signalOf(of) {
    const sims = parsed(String(of.subscriptionsJson ?? '[]'), []);
    const one = (type, strength) => `${type} ${Number(strength)}/4`;
    const said = sims.length > 1
        ? sims.map((sim, i) => `${sim.name || `SIM ${i + 1}`}: ${one(sim.networkType, sim.signalStrength)}`).join(' · ')
        : one(of.cellularNetworkType, of.cellularNetworkStrength);
    return { icon: String(of.iconName), text: said };
}

export function ask(call) {
    const all = (path, iface) => call(path, PROPERTIES, 'GetAll', [iface], '(s)');
    // One that goes away meanwhile is left out, and the rest shown.
    const orNull = (asked) => asked.catch(() => null);
    const each = (ids, what) => Promise.all(ids.map((id) => orNull(what(id)))).then((got) => got.filter((one) => one));

    function notification(device, number) {
        const path = `${partOf(device, 'notifications')}/${number}`;
        return all(path, `${DEVICE}.notifications.notification`).then((of) => ({
            id: String(number),
            app: String(of.appName),
            title: String(of.title),
            text: String(of.text),
            icon: of.hasIcon ? String(of.iconPath) : '',
            dismissable: !!of.dismissable,
            repliable: String(of.replyId ?? '') !== '',
        }));
    }

    function device(id) {
        return Promise.all([
            all(pathOf(id), DEVICE),
            call(pathOf(id), DEVICE, 'loadedPlugins', [], ''),
        ]).then(([of, loaded]) => {
            const has = (plugin) => loaded.some((name) => String(name) === `kdeconnect_${plugin}`);
            const parts = READ.map((plugin) => has(plugin) ? orNull(all(partOf(id, plugin), `${DEVICE}.${plugin}`)) : null);
            const numbers = has('notifications')
                ? orNull(call(partOf(id, 'notifications'), `${DEVICE}.notifications`, 'activeNotifications', [], ''))
                : null;
            return Promise.all([
                Promise.all(parts),
                Promise.resolve(numbers).then((numbers) => each(numbers ?? [], (number) => notification(id, number))),
            ]).then(([[battery, clipboard, signal, commands, keyboard, monitor], notifications]) => ({
                id,
                name: String(of.name),
                battery: battery?.hasBattery
                    ? { charge: Number(battery.charge), charging: !!battery.isCharging, icon: String(battery.iconName) }
                    : null,
                signal: signal ? signalOf(signal) : null,
                commands: commands ? commandsOf(commands) : [],
                canAddCommand: !!commands?.canAddCommand,
                canType: !!keyboard?.remoteState,
                // On its own it goes to the device anyway.
                canSendClipboard: !!clipboard?.isAutoShareDisabled,
                canShare: has('share'),
                canRing: has('findmyphone'),
                canBrowse: has('sftp'),
                hasMessages: has('sms'),
                monitor: monitor ? { active: !!monitor.active, error: String(monitor.lastError ?? '') } : null,
                notifications,
            }));
        });
    }

    return {
        /// Those that are paired, and the ones of them that are here.
        devices: () => Promise.all([
            call(ROOT, DAEMON, 'devices', [false, true], '(bb)'),
            call(ROOT, DAEMON, 'devices', [true, true], '(bb)').then((ids) => each(ids.map(String), device)),
        ]).then(([paired, here]) => ({
            paired: paired.length,
            here: here.sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id)),
        })),
        share: (id, urls) => call(partOf(id, 'share'), `${DEVICE}.share`, 'shareUrls', [Array.from(new Set(urls.map(String)))], '(as)'),
        ring: (id) => call(partOf(id, 'findmyphone'), `${DEVICE}.findmyphone`, 'ring', [], ''),
        sendClipboard: (id) => call(partOf(id, 'clipboard'), `${DEVICE}.clipboard`, 'sendClipboard', [], ''),
        /// Promises why they could not be opened, or nothing.
        browse: (id) => {
            const [path, iface] = [partOf(id, 'sftp'), `${DEVICE}.sftp`];
            return call(path, iface, 'startBrowsing', [], '').then((opened) => opened
                ? ''
                : call(path, iface, 'getMountError', [], '').then((why) => why || 'The files could not be opened.'));
        },
        messages: (id) => call(partOf(id, 'sms'), `${DEVICE}.sms`, 'launchApp', [], ''),
        run: (id, command) => call(partOf(id, 'remotecommands'), `${DEVICE}.remotecommands`, 'triggerCommand', [command], '(s)'),
        editCommands: (id) => call(partOf(id, 'remotecommands'), `${DEVICE}.remotecommands`, 'editCommands', [], ''),
        dismiss: (id, number) => call(`${partOf(id, 'notifications')}/${number}`, `${DEVICE}.notifications.notification`, 'dismiss', [], ''),
        reply: (id, number, said) => call(`${partOf(id, 'notifications')}/${number}`, `${DEVICE}.notifications.notification`, 'sendReply', [said], '(s)'),
/// A key as Qt has it: the other end knows which those are.
        type: (id, key, modifiers, said) => call(partOf(id, 'remotekeyboard'), `${DEVICE}.remotekeyboard`, 'sendQKeyEvent', [{ key, modifiers, text: said }], '(a{sv})'),
        /// Promises why it could not be started, or nothing.
        monitor: (id, on) => {
            const [path, iface] = [partOf(id, 'virtualmonitor'), `${DEVICE}.virtualmonitor`];
            if (!on) return call(path, iface, 'stop', [], '').then(() => '');
            return call(path, iface, 'requestVirtualMonitor', [], '')
                .then((started) => started ? '' : all(path, iface).then((of) => String(of.lastError ?? '')));
        },
    };
}

/// The objects to listen to, for `here` of `devices()`.
export function watched(here) {
    const parts = [...READ, 'notifications'];
    return [
        { path: ROOT, iface: DAEMON },
        // Plasma's JavaScript has no flatMap.
        ...here.reduce((all, { id, notifications }) => [
            ...all,
            { path: pathOf(id), iface: DEVICE },
            ...parts.map((plugin) => ({ path: partOf(id, plugin), iface: `${DEVICE}.${plugin}` })),
            ...notifications.map((one) => ({
                path: `${partOf(id, 'notifications')}/${one.id}`,
                iface: `${DEVICE}.notifications.notification`,
            })),
        ], []),
    ];
}
