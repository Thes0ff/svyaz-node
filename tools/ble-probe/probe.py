"""Local Svyaz Android GATT probe (Windows, Python 3.12)."""

import argparse
import asyncio
import json
import re
import sys
import time
from contextlib import asynccontextmanager
from pathlib import Path

SERVICE = "8d6f3a10-9c2b-4a51-8e7d-5347595a0001"
RX = SERVICE[:-1] + "2"
TX = SERVICE[:-1] + "3"


def frame_limit(mtu):
    if mtu < 23:
        raise ValueError("Invalid ATT MTU")
    return min(mtu - 3, 512)


async def scan(seconds, display):
    from bleak import BleakScanner

    devices, tags = {}, {}

    def seen(device, adv):
        tag = adv.service_data.get(SERVICE, b"")
        if SERVICE not in adv.service_uuids and not tag:
            return
        key = device.address
        first = key not in devices
        devices[key] = device
        old = tags.get(key)
        if len(tag) == 8:
            tags[key] = tag.hex()
        if display and (first or old != tags.get(key)):
            changed = " CHANGED" if old else ""
            print(f"peer={list(devices).index(key)+1} RSSI={adv.rssi} "
                  f"tag={tags.get(key, 'pending')}{changed}", flush=True)

    # Active scanning: service UUID and scan response may arrive separately.
    async with BleakScanner(seen, scanning_mode="active"):
        await asyncio.sleep(seconds)
    return devices


async def read_tx(client, tx):
    return await asyncio.wait_for(client.read_gatt_char(tx, use_cached=False), 5)


async def smoke(client, rx, tx):
    from bleak.exc import BleakError

    rejected = False
    try:
        await asyncio.wait_for(client.write_gatt_char(rx, bytes(4), response=True), 5)
    except BleakError as error:
        # WinRT versions differ in how they expose ATT protocol errors.
        code = getattr(error, "error_code", None)
        match = re.search(r"0x([0-9a-f]{2})\b", str(error), re.I)
        if code is None and match:
            code = int(match[1], 16)
        rejected = code == 13 or "invalid attribute value length" in str(error).lower()
        print("RX 4 bytes: ATT", code if isinstance(code, int) else "unknown")
    value = await read_tx(client, tx)
    print("TX bytes:", len(value))
    return rejected and not value


async def result(process):
    line = await asyncio.wait_for(process.stdout.readline(), 5)
    if not line:
        raise RuntimeError("helper stopped")
    return json.loads(line)


@asynccontextmanager
async def helper(path, *args):
    process = await asyncio.create_subprocess_exec(
        str(path), *args, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE)
    assert process.stdin is not None
    try:
        yield process
    finally:
        process.stdin.close()
        try:
            await asyncio.wait_for(process.wait(), 2)
        except TimeoutError:
            process.kill()
            await process.wait()


async def inspect(process, frame):
    process.stdin.write(frame.hex().encode("ascii") + b"\n")
    await process.stdin.drain()
    meta = await result(process)
    print(json.dumps(meta, separators=(",", ":")), flush=True)
    return meta


def summary(cases, packets):
    ok = True
    ids = {c["case"]: c["id"] for c in cases}
    # After hop2 appears, each complete rotation of the stable FIFO should
    # contain exactly one single, even though we wrote it twice.
    sequence = [p.get("id") for p in packets]
    anchors = [i for i, key in enumerate(sequence) if key == ids["hop2"]]
    for case in cases:
        name = case["case"]
        if name == "duplicate":
            counts = [sequence[a:b].count(ids["single"]) for a, b in zip(anchors, anchors[1:])]
            passed = bool(counts) and all(n == 1 for n in counts)
            print(name, "PASS" if passed else "FAIL", "complete cycles:", len(counts))
            ok &= passed
            continue
        expected = {"single": 0, "fragmented": 0, "hop2": 1}.get(name)
        matches = [p for p in packets if p.get("id") == case["id"]]
        passed = (not matches if expected is None else bool(matches) and all(
            p["valid"] and p["e2ee"] and p["hop"] == expected for p in matches))
        print(name, "PASS" if passed else "FAIL", "TX observations:", len(matches))
        ok &= passed
    return ok


async def inject(client, rx, tx, args, limit):
    async with helper(args.helper, "gen", "--max-frame", str(limit), "--live") as proc:
        cases = await result(proc)
        if len(cases[0]["frames"]) > 1:
            print("Single-frame SKIP: MTU < 170; sending minimal capsule in parts")
        for case in cases:
            frames = case["frames"]
            print("RX", case["case"], case["id"], "frames:", len(frames))
            if case["case"] == "fragmented":
                frames = reversed(frames)
            for frame in frames:
                await asyncio.wait_for(client.write_gatt_char(
                    rx, bytes.fromhex(frame), response=True), 5)
        packets = []
        deadline = time.monotonic() + args.seconds
        while time.monotonic() < deadline:
            frame = await read_tx(client, tx)
            if frame:
                meta = await inspect(proc, frame)
                if meta["valid"] is not None:
                    packets.append(meta)
            await asyncio.sleep(0.06 if frame else 0.3)
        return summary(cases, packets) and all(p["valid"] for p in packets)


async def connect(device, args):
    from bleak import BleakClient

    async with BleakClient(device, timeout=15, winrt={"use_cached_services": False}) as client:
        mtu = client.mtu_size
        limit = frame_limit(mtu)
        print(f"MTU={mtu} max_frame={limit}")
        service = client.services.get_service(SERVICE)
        if not service:
            return False
        rx, tx = service.get_characteristic(RX), service.get_characteristic(TX)
        print("RX", rx and rx.properties, "TX", tx and tx.properties)
        if not rx or not tx or "write" not in rx.properties or "read" not in tx.properties:
            return False
        if args.mode == "smoke":
            return await smoke(client, rx, tx)
        if args.mode == "inject":
            return await inject(client, rx, tx, args, limit)
        async with helper(args.helper, "inspect") as proc:
            while client.is_connected:
                frame = await read_tx(client, tx)
                if frame:
                    await inspect(proc, frame)
                await asyncio.sleep(0.2 if frame else 0.8)
        raise ConnectionError


async def run(args):
    from bleak.exc import BleakError

    if args.mode == "scan":
        return bool(await scan(args.seconds, True))
    while True:
        try:
            devices = await scan(5, False)
            if len(devices) > 1:
                print("Multiple peers; isolate one test Android")
                return False
            if not devices:
                raise ConnectionError
            return await connect(next(iter(devices.values())), args)
        except FileNotFoundError:
            raise
        except (BleakError, OSError, TimeoutError) as error:
            if args.mode != "watch":
                raise
            print(type(error).__name__, "rescan in 3s")
            await asyncio.sleep(3)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["scan", "smoke", "inject", "watch"])
    parser.add_argument("--helper", type=Path,
                        default=Path(__file__).with_name("svyaz-ble-helper.exe"))
    parser.add_argument("--seconds", type=int, default=20, help="scan or TX observation time")
    args = parser.parse_args()
    if args.seconds <= 0:
        parser.error("--seconds must be positive")
    args.helper = args.helper.resolve()
    try:
        passed = asyncio.run(run(args))
    except KeyboardInterrupt:
        return 130
    except ImportError:
        print("Check bleak installation in this Python environment")
        return 1
    except Exception as error:
        # WinRT exception messages can contain full Bluetooth addresses.
        print("FAIL", type(error).__name__)
        return 1
    print("PASS" if passed else "FAIL")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
