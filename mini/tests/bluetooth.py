#!/usr/bin/env python3
"""The simulated board on a simulated Bluetooth radio, used by a simulated
phone: find it, ask it, change it, update it. Needs `pip install bumble==0.0.236`.

    cargo build -p xng-mini-ble --example bluetooth && mini/tests/bluetooth.py
"""

import asyncio
import hashlib
import hmac
import json
import pathlib
import time

from bumble.controller import Controller
from bumble.core import UUID, AdvertisingData
from bumble.device import Device, Peer
from bumble.hci import Address
from bumble.host import Host
from bumble.link import LocalLink
from bumble.transport import open_transport

SERVICE, REQUEST, ANSWER = (f"4a799a7{n}-956c-4356-a502-9ec025244027" for n in "abc")
KEY = "ABCD-EFGH-JKMN"
IMAGE = "lilygo-t-display-s3-long"
PROGRAM = pathlib.Path(__file__).parent.parent / "target/debug/examples/bluetooth"


def firmware(version, size, image=IMAGE):
    """Passes for a firmware image."""
    data = bytearray(i * 7 // 5 & 255 for i in range(size))
    data[0] = 0xE9
    data[32:36] = bytes.fromhex("3254cdab")
    data[48:80] = version.encode().ljust(32, b"\0")
    data[80:112] = image.encode().ljust(32, b"\0")
    return bytes(data)


class Board:
    """An app's side of the connection."""

    async def connect(self, phone, address):
        self.connection = await phone.connect(address)
        peer = Peer(self.connection)
        await peer.request_mtu(247)
        await peer.discover_services()
        service = peer.get_services_by_uuid(UUID(SERVICE))[0]
        await service.discover_characteristics()
        find = lambda uuid: next(c for c in service.characteristics if str(c.uuid).lower() == uuid)
        self.request, self.received, self.news = find(REQUEST), b"", asyncio.Event()
        await peer.subscribe(find(ANSWER), self.heard)
        return self

    def heard(self, data):
        self.received += bytes(data)
        self.news.set()

    async def ask(self, method, path, body=b"", sign=False, confirmed=False):
        head = f"{method} /api/v1/{path} HTTP/1.1\r\nContent-Length: {len(body)}\r\n"
        if sign:
            nonce = (await self.ask("GET", "nonce"))[1]["nonce"]
            message = f"{method}\n/api/v1/{path}\n{nonce}\n".encode() + body
            head += f"Authorization: Airframes {nonce} {(signature := hmac.new(KEY.encode(), message, hashlib.sha256).hexdigest())}\r\n"
        data = head.encode() + b"\r\n" + body
        self.received = b""
        for i in range(0, len(data), 244):
            await self.request.write_value(data[i : i + 244], with_response=confirmed)
        async with asyncio.timeout(10):
            while True:
                head, end, answer = self.received.partition(b"\r\n\r\n")
                if end and len(answer) >= int(head.lower().split(b"content-length: ")[1].split(b"\r\n")[0]):
                    status = int(head.split()[1])
                    if sign and status != 401:
                        proof = hmac.new(KEY.encode(), f"answer\n{signature}\n{status}\n".encode() + answer, hashlib.sha256).hexdigest()
                        assert f"X-Airframes-Signature: {proof}\r\n".encode() in head + b"\r\n", head
                    return status, json.loads(answer)
                self.news.clear()
                await self.news.wait()

    async def update(self, data, announced=None):
        start = {"image": IMAGE, "size": len(data), "sha256": hashlib.sha256(announced or data).hexdigest()}
        status, answer = await self.ask("POST", "update", json.dumps(start).encode(), sign=True)
        assert status == 200, answer
        block = answer["block"]
        for i in range(0, len(data), block):
            status, last = await self.ask("PUT", f"update/{answer['id']}/{i}", data[i : i + block])
            if status != 200:
                break
        return status, last


class Strict(Controller):
    """The simulated radio of the board, which checks lengths as a real one does."""

    def on_packet(self, packet):
        # LE Set Extended Advertising Data, LE Set Extended Scan Response Data.
        if packet[:3] in (b"\x01\x37\x20", b"\x01\x38\x20"):
            assert packet[7] == len(packet) - 8, f"wrong length: {packet.hex()}"
            self.checked = True
        super().on_packet(packet)


async def main():
    link = LocalLink()
    async with await open_transport("tcp-server:127.0.0.1:9000") as port:
        radio = Strict("board", host_source=port.source, host_sink=port.sink, link=link, public_address="F0:F1:F2:F3:F4:F5")
        # The link looks up data by this one, whichever a radio advertises with.
        radio.random_address = radio.public_address
        program = await asyncio.create_subprocess_exec(PROGRAM, "127.0.0.1:9000", stdout=asyncio.subprocess.PIPE)
        said = []

        async def listen():
            async for line in program.stdout:
                said.append(line.decode().strip())

        listening = asyncio.create_task(listen())
        try:
            await use(link, said, radio)
        except BaseException:
            print("\n".join(said[-20:]))
            raise
        finally:
            if program.returncode is None:
                program.terminate()
            await listening


async def use(link, said, radio):
    phone = Device(name="phone", address=Address("C4:F2:17:1A:1D:BB"))
    phone.host = Host()
    phone.host.controller = Controller("phone", link=link)
    await phone.power_on()

    found = asyncio.get_running_loop().create_future()

    def advert(a):
        services = a.data.get_all(AdvertisingData.Type.COMPLETE_LIST_OF_128_BIT_SERVICE_CLASS_UUIDS) or [[]]
        if UUID(SERVICE) in services[0] and not found.done():
            found.set_result(a.address)

    phone.on("advertisement", advert)
    await phone.start_scanning(active=True)
    address = await asyncio.wait_for(found, 10)
    await phone.stop_scanning()
    # The simulated radio does not pass on scan responses.
    name = AdvertisingData.from_bytes(bytes(radio.advertising_sets[0].scan_response_data)).get(AdvertisingData.Type.COMPLETE_LOCAL_NAME)
    assert name == "airframes-8ad404", name
    assert radio.checked
    print("found", name)

    board = await Board().connect(phone, address)
    status, info = await board.ask("GET", "system/info", confirmed=True)
    assert (status, info["hostname"], info["image"]) == (200, name, IMAGE), info
    assert (await board.ask("GET", "config"))[0] == 401
    assert (await board.ask("GET", "config", sign=True))[0] == 200
    assert (await board.ask("PUT", "config", b'{"name":"Roof"}'))[0] == 401
    status, config = await board.ask("PUT", "config", b'{"name":"Roof"}', sign=True)
    assert (status, config["name"]) == (200, "Roof")
    print("asked and changed")

    status, answer = await board.update(firmware("9.0.0", 20_000), announced=b"other")
    assert status == 422, answer
    status, answer = await board.update(firmware("9.0.0", 20_000, "another-board"))
    assert status == 422, answer
    assert (await board.ask("GET", "system/info"))[1]["firmware"] != "9.0.0"
    began = time.monotonic()
    status, answer = await board.update(firmware("9.0.0", 1_200_001))
    assert (status, answer["restarting"]) == (200, True), answer
    assert (await board.ask("GET", "system/info"))[1]["firmware"] == "9.0.0"
    print(f"updated in {time.monotonic() - began:.0f} s")

    # The next app gets in once this one has left, or has only gone quiet.
    await board.connection.disconnect()
    board = await Board().connect(phone, address)
    assert (await board.ask("GET", "system/info"))[0] == 200
    await board.request.write_value(b"nonsense\r\n\r\n", with_response=False)
    gone = asyncio.get_running_loop().create_future()
    board.connection.on("disconnection", lambda _: gone.done() or gone.set_result(None))
    await asyncio.wait_for(gone, 10)
    board = await Board().connect(phone, address)
    assert (await board.ask("GET", "system/info"))[0] == 200
    print("left and came back")
    assert not any(l.startswith("trouble") for l in said)


if __name__ == "__main__":
    asyncio.run(main())
