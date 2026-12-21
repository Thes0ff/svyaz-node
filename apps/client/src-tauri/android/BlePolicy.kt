package app.svyaz.node

import android.bluetooth.BluetoothGatt
import android.bluetooth.le.AdvertiseCallback

// ATT Error Response has a single octet for the error code.
internal fun writeStatus(offset: Int, size: Int, permitted: Boolean, prepared: Boolean, space: Boolean) = when {
    offset != 0 -> BluetoothGatt.GATT_INVALID_OFFSET
    size !in 13..512 -> BluetoothGatt.GATT_INVALID_ATTRIBUTE_LENGTH
    !permitted -> BluetoothGatt.GATT_WRITE_NOT_PERMITTED
    prepared -> BluetoothGatt.GATT_REQUEST_NOT_SUPPORTED
    !space -> 0x11 // ATT Insufficient Resources
    else -> BluetoothGatt.GATT_SUCCESS
}

internal fun readStatus(offset: Int, permitted: Boolean) = when {
    offset != 0 -> BluetoothGatt.GATT_INVALID_OFFSET
    !permitted -> BluetoothGatt.GATT_READ_NOT_PERMITTED
    else -> BluetoothGatt.GATT_SUCCESS
}

internal fun advertRetryMs(code: Int, attempt: Int): Long? = when (code) {
    AdvertiseCallback.ADVERTISE_FAILED_TOO_MANY_ADVERTISERS,
    AdvertiseCallback.ADVERTISE_FAILED_INTERNAL_ERROR,
    AdvertiseCallback.ADVERTISE_FAILED_ALREADY_STARTED -> if (attempt < 3) 2_000L shl attempt else null
    else -> null
}

internal class PeerBackoff {
    private data class Failure(val at: Long, val delay: Long)
    private val failures = linkedMapOf<String, Failure>()

    fun allowed(address: String, now: Long): Boolean {
        val last = failures[address] ?: return true
        return now - last.at >= last.delay
    }

    fun fail(address: String, now: Long): Long {
        prune(now)
        val last = failures.remove(address)
        val delay = if (last == null) 15_000L else minOf(120_000L, last.delay * 2)
        if (failures.size >= 64) failures.remove(failures.keys.first())
        failures[address] = Failure(now, delay)
        return delay
    }

    fun prune(now: Long) {
        failures.values.removeAll { now - it.at >= 600_000L }
    }

    fun reset(address: String) { failures.remove(address) }
    fun clear() = failures.clear()
}
