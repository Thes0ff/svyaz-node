package app.svyaz.node

import android.Manifest.permission.*
import android.app.*
import android.bluetooth.*
import android.bluetooth.le.*
import android.content.*
import android.content.pm.PackageManager
import android.os.*
import android.util.Log
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import java.util.UUID
import org.json.JSONArray

private val SERVICE = UUID.fromString("8d6f3a10-9c2b-4a51-8e7d-5347595a0001")
private val RX = UUID.fromString("8d6f3a10-9c2b-4a51-8e7d-5347595a0002")
private val TX = UUID.fromString("8d6f3a10-9c2b-4a51-8e7d-5347595a0003")
private const val CHANNEL = "svyaz_ble_v1"
private const val TAG = "SvyazBle"
private var running: BlePlugin? = null

class BleForegroundService : Service() {
    override fun onBind(intent: Intent?) = null
    override fun onStartCommand(intent: Intent?, flags: Int, id: Int): Int {
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.ble_channel), NotificationManager.IMPORTANCE_LOW))
        val stop = PendingIntent.getBroadcast(this, 0, Intent(this, BleStopReceiver::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
        val note = Notification.Builder(this, CHANNEL).setSmallIcon(R.drawable.ic_stat_svyaz)
            .setContentTitle(getString(R.string.ble_active)).setOngoing(true)
            .addAction(Notification.Action.Builder(null, getString(R.string.ble_stop), stop).build()).build()
        try {
            startForeground(6213, note) // connectedDevice is declared in the manifest
            if (running == null) stopSelf()
        } catch (_: RuntimeException) { running?.shutdown("error"); stopSelf() }
        return START_NOT_STICKY
    }
}

class BleStopReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent?) {
        running?.shutdown()
        context.stopService(Intent(context, BleForegroundService::class.java))
    }
}

// Compute one ATT value at a time. Never materialize the entire fragmented queue.
private class Cursor {
    var mtu = 23
    private var packet = 0
    private var offset = 0
    private var current: ByteArray? = null
    private var hash = byteArrayOf()
    private var width = 8
    fun next(packets: List<ByteArray>): ByteArray {
        if (packets.isEmpty()) return byteArrayOf()
        packet %= packets.size
        val bytes = packets[packet]
        if (current?.contentEquals(bytes) != true || width != (mtu - 15).coerceIn(8, 500)) {
            current = bytes
            hash = MessageDigest.getInstance("SHA-256").digest(bytes).copyOf(8)
            width = (mtu - 15).coerceIn(8, 500)
            offset = 0
        }
        val size = minOf(width, bytes.size - offset)
        val frame = ByteBuffer.allocate(12 + size).put(hash).putShort((offset / width).toShort())
            .putShort(((bytes.size + width - 1) / width).toShort()).put(bytes, offset, size).array()
        offset += size
        if (offset == bytes.size) { offset = 0; packet++ }
        return frame
    }
}

@TauriPlugin
class BlePlugin(private val host: Activity) : Plugin(host) {
    // All radio state and GATT callbacks run on this looper, including timeouts.
    private val handler = Handler(Looper.getMainLooper())
    private val manager get() = host.getSystemService(BluetoothManager::class.java)
    private val permissions = if (Build.VERSION.SDK_INT >= 31)
        listOf(BLUETOOTH_SCAN, BLUETOOTH_CONNECT, BLUETOOTH_ADVERTISE) else listOf(ACCESS_FINE_LOCATION)
    private val inbound = ArrayDeque<String>()
    private val neighbours = mutableMapOf<BluetoothDevice, Cursor>()
    private val waiting = linkedSetOf<BluetoothDevice>()
    private val backoff = PeerBackoff()
    private var nextRejectLog = 0L
    private var packets = emptyList<ByteArray>()
    private var state = "disabled"
    private var server: BluetoothGattServer? = null
    private var client: BluetoothGatt? = null
    private var ready = false
    private var scan: ScanCallback? = null
    private var advert: AdvertiseCallback? = null
    private var lastScan = -10000L
    private fun granted(name: String) = host.checkSelfPermission(name) == PackageManager.PERMISSION_GRANTED
    private fun problem(): String? {
        val adapter = manager.adapter ?: return "unsupported"
        return when {
            !host.packageManager.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH_LE) -> "unsupported"
            !permissions.all(::granted) -> "permission_required"
            !adapter.isEnabled -> "bluetooth_off"
            !adapter.isMultipleAdvertisementSupported -> "unsupported"
            else -> null
        }
    }
    private fun snapshot() = JSObject().apply {
        val peers = neighbours.keys.toMutableSet()
        if (ready) client?.let { peers.add(it.device) }
        put("state", if (peers.isEmpty()) state else "connected")
        put("peers", peers.size)
        put("frames", JSONArray(inbound.toList()))
        inbound.clear()
    }
    private fun record(bytes: ByteArray) {
        if (bytes.size in 13..512 && inbound.size < 512) inbound.addLast(Base64.getEncoder().encodeToString(bytes))
    }
    private fun guarded(action: () -> Unit) {
        if (running !== this) return
        try { action() } catch (_: SecurityException) { shutdown("permission_required") }
        catch (_: RuntimeException) { shutdown("error") }
    }

    private fun setupServer() {
        val callback = object : BluetoothGattServerCallback() {
            fun dispatch(action: (BluetoothGattServer) -> Unit) {
                handler.post { guarded { if (serverCallback === this) server?.let(action) } }
            }
            override fun onServiceAdded(status: Int, service: BluetoothGattService) = dispatch {
                if (status == BluetoothGatt.GATT_SUCCESS) advertise() else shutdown("error")
            }
            override fun onConnectionStateChange(d: BluetoothDevice, status: Int, newState: Int) = dispatch {
                val connected = newState == BluetoothProfile.STATE_CONNECTED && status == 0
                Log.d(TAG, "server ${if (connected) "connect" else "disconnect"} status=$status state=$newState")
                if (!connected) {
                    neighbours.remove(d)
                    // Legacy advertising has no per-link stop or liveness callback. Android
                    // manages it across disconnects; avoid racing its automatic re-enable.
                    // The scheduled tag rotation also refreshes a silently lost advert.
                } else if (neighbours.size < 8) {
                    waiting.remove(d)
                    neighbours[d] = Cursor()
                } else it.cancelConnection(d)
            }
            override fun onMtuChanged(d: BluetoothDevice, mtu: Int) = dispatch {
                Log.d(TAG, "server mtu=$mtu")
                neighbours[d]?.mtu = mtu
            }
            override fun onCharacteristicWriteRequest(d: BluetoothDevice, id: Int, c: BluetoothGattCharacteristic,
                prepared: Boolean, response: Boolean, offset: Int, value: ByteArray) = dispatch {
                val status = writeStatus(offset, value.size, d in neighbours && c.uuid == RX, prepared, inbound.size < 512)
                if (status == BluetoothGatt.GATT_SUCCESS) record(value)
                else if (SystemClock.elapsedRealtime() >= nextRejectLog) {
                    nextRejectLog = SystemClock.elapsedRealtime() + 5_000
                    Log.w(TAG, "write rejected len=${value.size} att=$status")
                }
                if (response) it.sendResponse(d, id, status, 0, null)
            }
            override fun onCharacteristicReadRequest(d: BluetoothDevice, id: Int, offset: Int, c: BluetoothGattCharacteristic) = dispatch {
                val cursor = neighbours[d]
                val status = readStatus(offset, c.uuid == TX && cursor != null)
                val value = if (status == BluetoothGatt.GATT_SUCCESS) cursor?.next(packets) else null
                it.sendResponse(d, id, status, offset, value)
            }
        }
        serverCallback = callback
        val g = checkNotNull(manager.openGattServer(host, callback))
        server = g
        val service = BluetoothGattService(SERVICE, BluetoothGattService.SERVICE_TYPE_PRIMARY)
        service.addCharacteristic(BluetoothGattCharacteristic(RX, BluetoothGattCharacteristic.PROPERTY_WRITE, BluetoothGattCharacteristic.PERMISSION_WRITE))
        service.addCharacteristic(BluetoothGattCharacteristic(TX, BluetoothGattCharacteristic.PROPERTY_READ, BluetoothGattCharacteristic.PERMISSION_READ))
        check(g.addService(service))
    }
    private var serverCallback: BluetoothGattServerCallback? = null

    private fun advertise(attempt: Int = 0) {
        val radio = checkNotNull(manager.adapter.bluetoothLeAdvertiser)
        advert?.let { radio.stopAdvertising(it) }
        val callback = object : AdvertiseCallback() {
            override fun onStartSuccess(settings: AdvertiseSettings) {
                if (advert !== this) return
                Log.d(TAG, "advert started attempt=$attempt")
                handler.postDelayed({ guarded { if (advert === this) advertise() } }, 300_000)
            }
            override fun onStartFailure(code: Int) {
                if (advert !== this) return
                val delay = advertRetryMs(code, attempt)
                Log.w(TAG, "advert error=$code attempt=$attempt retryMs=$delay")
                if (delay == null) shutdown("error")
                else handler.postDelayed({ guarded { if (advert === this) advertise(attempt + 1) } }, delay)
            }
        }
        advert = callback
        val uuid = ParcelUuid(SERVICE)
        val tag = ByteArray(8).also { SecureRandom().nextBytes(it) }
        // Separate scan response keeps both legacy payloads below 31 bytes.
        radio.startAdvertising(AdvertiseSettings.Builder().setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_BALANCED).setConnectable(true).build(),
            AdvertiseData.Builder().addServiceUuid(uuid).build(),
            AdvertiseData.Builder().addServiceData(uuid, tag).build(), callback)
    }

    private fun scanNearby() {
        val callback = object : ScanCallback() {
            override fun onScanResult(type: Int, result: ScanResult) {
                if (scan !== this || waiting.size >= 16) return
                val d = result.device
                if (d !in neighbours && d != client?.device && backoff.allowed(d.address, SystemClock.elapsedRealtime())) waiting.add(d)
            }
            override fun onScanFailed(code: Int) { if (scan === this) shutdown("error") }
        }
        scan = callback
        lastScan = SystemClock.elapsedRealtime()
        val filter = ScanFilter.Builder().setServiceUuid(ParcelUuid(SERVICE)).build()
        val settings = ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_BALANCED).build()
        checkNotNull(manager.adapter.bluetoothLeScanner).startScan(listOf(filter), settings, callback)
        connectOne()
    }

    private var phase = "connect"
    private val timeout = Runnable { closeClient("timeout") }
    private fun defer(device: BluetoothDevice) {
        val delay = backoff.fail(device.address, SystemClock.elapsedRealtime())
        Log.d(TAG, "client backoffMs=$delay")
    }
    private fun closeClient(reason: String, status: Int? = null, retry: Boolean = true) {
        handler.removeCallbacks(timeout)
        ready = false
        val g = client ?: return
        client = null
        Log.d(TAG, "client disconnect phase=$phase reason=$reason status=$status")
        if (retry) defer(g.device)
        runCatching { g.close() }
    }
    private fun connectOne() {
        val now = SystemClock.elapsedRealtime()
        backoff.prune(now)
        if (client == null && waiting.isNotEmpty()) {
            val device = waiting.first()
            waiting.remove(device)
            if (device !in neighbours && backoff.allowed(device.address, now)) {
                phase = "connect"
                Log.d(TAG, "client connect")
                client = device.connectGatt(host, false, Link(), BluetoothDevice.TRANSPORT_LE, BluetoothDevice.PHY_LE_1M_MASK, handler)
                if (client == null) defer(device) else handler.postDelayed(timeout, 12_000)
            }
        }
        handler.postDelayed({ guarded { connectOne() } }, 1000)
    }

    // One outstanding operation. Each callback advances exactly one step.
    private inner class Link : BluetoothGattCallback() {
        private val cursor = Cursor()
        private var started = SystemClock.elapsedRealtime()
        private lateinit var rx: BluetoothGattCharacteristic
        private lateinit var tx: BluetoothGattCharacteristic
        private fun step(g: BluetoothGatt, expected: String, action: () -> Unit) {
            if (client !== g || phase != expected) return
            handler.removeCallbacks(timeout)
            guarded {
                handler.postDelayed(timeout, 12_000)
                action()
            }
        }
        override fun onConnectionStateChange(g: BluetoothGatt, s: Int, newState: Int) {
            if (client !== g) return
            if (s != 0 || newState != BluetoothProfile.STATE_CONNECTED) return closeClient("state=$newState", s)
            Log.d(TAG, "client connected status=$s phase=$phase")
            step(g, "connect") { phase = "mtu"; if (!g.requestMtu(517)) discover(g) }
        }
        private fun discover(g: BluetoothGatt) {
            phase = "discover"
            if (!g.discoverServices()) closeClient("discovery rejected")
        }
        override fun onMtuChanged(g: BluetoothGatt, mtu: Int, s: Int) = step(g, "mtu") {
            Log.d(TAG, "client mtu=$mtu status=$s")
            if (s == 0) cursor.mtu = mtu
            discover(g)
        }
        override fun onServicesDiscovered(g: BluetoothGatt, s: Int) = step(g, "discover") {
            val service = g.getService(SERVICE)
            if (s != 0) return@step closeClient("discovery failed", s)
            if (service == null) return@step closeClient("missing service", s)
            rx = service.getCharacteristic(RX) ?: return@step closeClient("missing RX", s)
            tx = service.getCharacteristic(TX) ?: return@step closeClient("missing TX", s)
            Log.d(TAG, "client discovery ok")
            ready = true
            send(g)
        }
        private fun send(g: BluetoothGatt) {
            if (waiting.isNotEmpty() && SystemClock.elapsedRealtime() - started > 60_000) return closeClient("rotate", retry = false)
            if (packets.isEmpty()) return read(g)
            phase = "write"
            rx.writeType = BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
            rx.value = cursor.next(packets)
            if (!g.writeCharacteristic(rx)) closeClient("write rejected")
        }
        private fun read(g: BluetoothGatt) {
            phase = "read"
            if (!g.readCharacteristic(tx)) closeClient("read rejected")
        }
        override fun onCharacteristicWrite(g: BluetoothGatt, c: BluetoothGattCharacteristic, s: Int) = step(g, "write") {
            if (s == 0) read(g) else closeClient("write failed", s)
        }
        override fun onCharacteristicRead(g: BluetoothGatt, c: BluetoothGattCharacteristic, s: Int) =
            onCharacteristicRead(g, c, c.value ?: byteArrayOf(), s)
        override fun onCharacteristicRead(g: BluetoothGatt, c: BluetoothGattCharacteristic, value: ByteArray, s: Int) = step(g, "read") {
            if (s != 0) return@step closeClient("read failed", s)
            if (value.isNotEmpty() && value.size !in 13..512) return@step closeClient("invalid frame length", s)
            backoff.reset(g.device.address)
            record(value)
            phase = "next"
            handler.postDelayed({ step(g, "next") { send(g) } }, if (value.isEmpty() && packets.isEmpty()) 850L else 10L)
        }
    }

    fun shutdown(reason: String = "disabled") {
        state = reason
        if (running !== this) return
        running = null
        handler.removeCallbacksAndMessages(null)
        runCatching { scan?.let { manager.adapter.bluetoothLeScanner?.stopScan(it) } }
        runCatching { advert?.let { manager.adapter.bluetoothLeAdvertiser?.stopAdvertising(it) } }
        scan = null; advert = null; serverCallback = null
        closeClient("shutdown", retry = false)
        backoff.clear()
        runCatching { server?.close() }
        server = null
        neighbours.clear(); inbound.clear(); waiting.clear(); packets = emptyList()
        host.stopService(Intent(host, BleForegroundService::class.java))
    }

    @Command fun start(invoke: Invoke) = host.runOnUiThread {
        fun begin() {
            val issue = problem()
            if (issue != null) shutdown(issue)
            else if (running !== this) {
                running = this
                state = "scanning"
                guarded {
                    host.startForegroundService(Intent(host, BleForegroundService::class.java))
                    setupServer()
                    handler.postDelayed({ guarded { scanNearby() } }, (lastScan + 7000 - SystemClock.elapsedRealtime()).coerceAtLeast(0))
                }
            }
            invoke.resolve(snapshot())
        }
        if (problem() != "permission_required") begin()
        else try { (host as MainActivity).requestPermissions(permissions.filterNot(::granted).toTypedArray()) { begin() } }
        catch (_: RuntimeException) { shutdown("permission_required"); invoke.resolve(snapshot()) }
    }
    @Command fun stop(invoke: Invoke) = host.runOnUiThread { shutdown(); invoke.resolve(snapshot()) }
    @Command fun exchange(invoke: Invoke) = host.runOnUiThread {
        guarded {
            problem()?.let { shutdown(it); return@guarded }
            invoke.getArgs().optJSONArray("packets")?.let { array ->
                require(array.length() <= 500)
                packets = (0 until array.length()).map { i ->
                    Base64.getDecoder().decode(array.getString(i)).also { require(it.size in 35..4096) }
                }
            }
        }
        invoke.resolve(snapshot())
    }
    override fun onDestroy(activity: androidx.appcompat.app.AppCompatActivity) { shutdown() }
}
