#!/usr/bin/env python3
"""Extract and compare macOS Mach-O CodeDirectory build rules.

Implements team-independent ("devproof") verification of signed macOS arm64
Mach-O binaries and single-executable .app bundles: two copies signed by
different Apple teams produce different CDHashes, yet match if and only if
their code pages, execution-relevant Mach-O/CodeDirectory headers (with only
the three signature-dependent size fields on page 0 masked), XML and DER
entitlements (excluding signer-specific identity values), and bundle templates
match.

Note: extract/compare verifies internal CodeSignature consistency (code pages,
entitlements, Info.plist, CodeResources) against the CodeDirectory, not Apple's
CMS/X.509 certificate chain or unsealed files on disk; verify untrusted bundles
with `codesign --verify --deep --strict` (or App Attest) alongside this rule.
Multi-executable .app bundles whose CodeResources pin nested executables'
cdhashes/requirements require recursive nested-code verification.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import plistlib
import re
import struct
import sys
from pathlib import Path
from typing import Any

SCHEMA_VERSION = 1

MH_MAGIC_64 = 0xFEEDFACF
FAT_MAGICS = {0xCAFEBABE, 0xBEBAFECA, 0xCAFEBABF, 0xBFBAFECA}

LC_SEGMENT_64 = 0x19
LC_UUID = 0x1B
LC_CODE_SIGNATURE = 0x1D

CSMAGIC_EMBEDDED_SIGNATURE = 0xFADE0CC0
CSMAGIC_CODEDIRECTORY = 0xFADE0C02
CSMAGIC_EMBEDDED_ENTITLEMENTS = 0xFADE7171
CSMAGIC_EMBEDDED_DER_ENTITLEMENTS = 0xFADE7172

CSSLOT_CODEDIRECTORY = 0x0
CSSLOT_ENTITLEMENTS = 0x5
CSSLOT_DER_ENTITLEMENTS = 0x7
CSSLOT_ALTERNATE_START = 0x1000
CSSLOT_ALTERNATE_END = 0x1005

CS_HASHTYPE_SHA256 = 2
CS_ADHOC = 0x00000002
CS_RUNTIME = 0x00010000

SIGNER_VARIABLE_ENTITLEMENT_KEYS = frozenset(
    {
        "com.apple.application-identifier",
        "com.apple.developer.team-identifier",
        "keychain-access-groups",
    }
)

# Special slots permitted in CodeDirectory:
# -1 Info.plist (.app only), -2 internal requirements (signer-bound, free),
# -3 CodeResources (.app only), -5 XML entitlements, -7 DER entitlements.
ALLOWED_SPECIAL_SLOTS_MACHO = frozenset({"-2", "-5", "-7"})
ALLOWED_SPECIAL_SLOTS_APP = frozenset({"-1", "-2", "-3", "-5", "-7"})

BUNDLE_ID_RE = re.compile(r"^[A-Za-z0-9.-]+$")
PROFILE_HASH_B64_RE = re.compile(r"^[A-Za-z0-9+/]{43}=$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
HEX40_RE = re.compile(r"^[0-9a-f]{40}$")
HEX32_RE = re.compile(r"^[0-9a-f]{32}$")


class CodeDirectoryError(ValueError):
    """Raised when a Mach-O, CodeSignature, DER entitlement, JSON rule, or bundle is invalid."""


def _sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _parse_der_tlv(data: bytes, offset: int) -> tuple[int, bytes, int]:
    """Parse one canonical ASN.1 DER TLV starting at offset.

    Returns (tag, value_bytes, next_offset). Rejects multi-byte high-tag form
    and non-canonical lengths.
    """
    if offset >= len(data):
        raise CodeDirectoryError("unexpected end of DER input")
    tag = data[offset]
    if (tag & 0x1F) == 0x1F:
        raise CodeDirectoryError(f"unsupported ASN.1 high-tag form {tag:#x}")
    offset += 1
    if offset >= len(data):
        raise CodeDirectoryError("truncated DER length")
    first_len = data[offset]
    offset += 1
    if first_len < 0x80:
        length = first_len
    else:
        num_octets = first_len & 0x7F
        if num_octets == 0:
            raise CodeDirectoryError("indefinite DER length is forbidden")
        if offset + num_octets > len(data):
            raise CodeDirectoryError("truncated DER long-form length")
        len_bytes = data[offset : offset + num_octets]
        if len_bytes[0] == 0:
            raise CodeDirectoryError("non-canonical DER length leading zero")
        length = int.from_bytes(len_bytes, "big")
        if length < 0x80:
            raise CodeDirectoryError("non-canonical DER long-form length")
        offset += num_octets
    end = offset + length
    if end > len(data):
        raise CodeDirectoryError("DER value extends past input")
    return tag, data[offset:end], end


def _decode_der_entitlement_value(tag: int, val_bytes: bytes) -> Any:
    """Decode a canonical Apple DER entitlement value to a Python object for XML equivalence."""
    if tag == 0x01:  # BOOLEAN
        if val_bytes == b"\x00":
            return False
        if val_bytes == b"\xff":
            return True
        raise CodeDirectoryError(f"non-canonical DER BOOLEAN {val_bytes.hex()}")
    if tag == 0x02:  # INTEGER
        if len(val_bytes) == 0:
            raise CodeDirectoryError("empty DER INTEGER")
        if len(val_bytes) > 1 and (
            (val_bytes[0] == 0x00 and (val_bytes[1] & 0x80) == 0)
            or (val_bytes[0] == 0xFF and (val_bytes[1] & 0x80) != 0)
        ):
            raise CodeDirectoryError("non-canonical DER INTEGER")
        return int.from_bytes(val_bytes, "big", signed=True)
    if tag == 0x04:  # OCTET STRING
        return val_bytes
    if tag == 0x0C:  # UTF8String
        try:
            return val_bytes.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise CodeDirectoryError("invalid UTF-8 in DER entitlement string") from exc
    if tag == 0x30:  # SEQUENCE (array)
        items = []
        pos = 0
        while pos < len(val_bytes):
            etag, eval_bytes, pos = _parse_der_tlv(val_bytes, pos)
            items.append(_decode_der_entitlement_value(etag, eval_bytes))
        return items
    if tag == 0xB0:  # CONTEXT [16] CONSTRUCTED (nested dict)
        result: dict[str, Any] = {}
        pos = 0
        while pos < len(val_bytes):
            stag, sval, pos = _parse_der_tlv(val_bytes, pos)
            if stag != 0x30:
                raise CodeDirectoryError(f"expected SEQUENCE in nested DER dict, got {stag:#x}")
            ktag, kbytes, spos = _parse_der_tlv(sval, 0)
            if ktag != 0x0C:
                raise CodeDirectoryError(f"expected UTF8String key in nested DER dict, got {ktag:#x}")
            try:
                k = kbytes.decode("utf-8")
            except UnicodeDecodeError as exc:
                raise CodeDirectoryError("invalid UTF-8 in nested DER dict key") from exc
            if k in result:
                raise CodeDirectoryError(f"duplicate key {k!r} in nested DER dict")
            vtag, vbytes, spos = _parse_der_tlv(sval, spos)
            if spos != len(sval):
                raise CodeDirectoryError(f"trailing bytes in nested DER dict entry {k!r}")
            result[k] = _decode_der_entitlement_value(vtag, vbytes)
        return result
    raise CodeDirectoryError(f"unsupported DER entitlement value tag {tag:#x}")


def parse_der_entitlements(blob: bytes) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """Parse an Apple CSMAGIC_EMBEDDED_DER_ENTITLEMENTS blob into ordered entries and decoded dict."""
    if len(blob) < 8:
        raise CodeDirectoryError("DER entitlements blob shorter than 8 bytes")
    magic, length = struct.unpack_from(">II", blob, 0)
    if magic != CSMAGIC_EMBEDDED_DER_ENTITLEMENTS:
        raise CodeDirectoryError(f"unexpected DER entitlements magic {magic:#x}")
    if length != len(blob):
        raise CodeDirectoryError(
            f"DER entitlements length mismatch: header={length}, actual={len(blob)}"
        )

    payload = blob[8:]
    outer_tag, outer_val, next_off = _parse_der_tlv(payload, 0)
    if next_off != len(payload):
        raise CodeDirectoryError("trailing bytes after DER entitlements outer TLV")
    if outer_tag != 0x70:
        raise CodeDirectoryError(
            f"expected DER entitlements outer tag 0x70, got {outer_tag:#x}"
        )

    ver_tag, ver_val, pos = _parse_der_tlv(outer_val, 0)
    if ver_tag != 0x02 or ver_val != b"\x01":
        raise CodeDirectoryError(
            f"unsupported DER entitlements version tag={ver_tag:#x} val={ver_val.hex()}"
        )

    dict_tag, dict_val, pos = _parse_der_tlv(outer_val, pos)
    if pos != len(outer_val):
        raise CodeDirectoryError("trailing bytes in DER entitlements container")
    if dict_tag != 0xB0:
        raise CodeDirectoryError(
            f"expected DER entitlements dictionary tag 0xb0, got {dict_tag:#x}"
        )

    entries: list[dict[str, Any]] = []
    decoded_dict: dict[str, Any] = {}
    dpos = 0
    while dpos < len(dict_val):
        seq_tag, seq_val, dpos = _parse_der_tlv(dict_val, dpos)
        if seq_tag != 0x30:
            raise CodeDirectoryError(
                f"expected DER entitlement entry SEQUENCE (0x30), got {seq_tag:#x}"
            )
        key_tag, key_bytes, spos = _parse_der_tlv(seq_val, 0)
        if key_tag != 0x0C:
            raise CodeDirectoryError(
                f"expected DER entitlement key UTF8String (0x0c), got {key_tag:#x}"
            )
        try:
            key = key_bytes.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise CodeDirectoryError("invalid UTF-8 in DER entitlement key") from exc
        if key in decoded_dict:
            raise CodeDirectoryError(f"duplicate DER entitlement key {key!r}")

        val_start = spos
        val_tag, val_bytes, spos = _parse_der_tlv(seq_val, spos)
        if spos != len(seq_val):
            raise CodeDirectoryError(
                f"trailing bytes in DER entitlement entry for {key!r}"
            )
        raw_value_tlv = seq_val[val_start:spos]
        decoded_val = _decode_der_entitlement_value(val_tag, val_bytes)
        decoded_dict[key] = decoded_val

        entry: dict[str, Any] = {
            "key": key,
            "signer_variable": key in SIGNER_VARIABLE_ENTITLEMENT_KEYS,
        }
        if key in SIGNER_VARIABLE_ENTITLEMENT_KEYS:
            if key in ("com.apple.application-identifier", "com.apple.developer.team-identifier"):
                if val_tag != 0x0C or not isinstance(decoded_val, str):
                    raise CodeDirectoryError(
                        f"expected UTF8String for {key!r}, got tag {val_tag:#x}"
                    )
                entry["value_utf8"] = decoded_val
            elif key == "keychain-access-groups":
                if val_tag != 0x30 or not isinstance(decoded_val, list) or not all(
                    isinstance(x, str) for x in decoded_val
                ):
                    raise CodeDirectoryError(
                        f"expected SEQUENCE of UTF8String for {key!r}, got tag {val_tag:#x}"
                    )
                entry["value_list"] = decoded_val
        else:
            entry["value_der_hex"] = raw_value_tlv.hex()
        entries.append(entry)

    return entries, decoded_dict


def parse_xml_entitlements(blob: bytes) -> dict[str, Any]:
    """Parse an Apple CSMAGIC_EMBEDDED_ENTITLEMENTS XML plist blob."""
    if len(blob) < 8:
        raise CodeDirectoryError("XML entitlements blob shorter than 8 bytes")
    magic, length = struct.unpack_from(">II", blob, 0)
    if magic != CSMAGIC_EMBEDDED_ENTITLEMENTS:
        raise CodeDirectoryError(f"unexpected XML entitlements magic {magic:#x}")
    if length != len(blob):
        raise CodeDirectoryError(
            f"XML entitlements length mismatch: header={length}, actual={len(blob)}"
        )
    try:
        parsed = plistlib.loads(blob[8:])
    except Exception as exc:
        raise CodeDirectoryError(f"malformed XML entitlements plist: {exc}") from exc
    if not isinstance(parsed, dict):
        raise CodeDirectoryError("XML entitlements root must be a dictionary")
    return parsed


def _exact_typed_equal(a: Any, b: Any) -> bool:
    """Compare decoded entitlement values strictly (distinguishing bool from int)."""
    if type(a) is not type(b):
        return False
    if isinstance(a, dict):
        return a.keys() == b.keys() and all(_exact_typed_equal(a[k], b[k]) for k in a)
    if isinstance(a, list):
        return len(a) == len(b) and all(_exact_typed_equal(x, y) for x, y in zip(a, b))
    return bool(a == b)


def _parse_macho_64(data: bytes) -> dict[str, Any]:
    if len(data) < 32:
        raise CodeDirectoryError("file is shorter than a 64-bit Mach-O header")
    magic, cputype, cpusubtype, filetype, ncmds, sizeofcmds, flags, _reserved = (
        struct.unpack_from("<IIIIIIII", data, 0)
    )
    if magic in FAT_MAGICS:
        raise CodeDirectoryError(
            "universal/fat Mach-O binaries are not supported; pass thin arm64 binary"
        )
    if magic != MH_MAGIC_64:
        raise CodeDirectoryError(
            f"unsupported Mach-O magic {magic:#x} (expected MH_MAGIC_64)"
        )
    if 32 + sizeofcmds > len(data):
        raise CodeDirectoryError("Mach-O load commands extend past end of file")

    linkedit: dict[str, int] | None = None
    cs_dataoff: int | None = None
    cs_datasize: int | None = None
    cs_datasize_off: int | None = None
    lc_uuid: dict[str, Any] | None = None

    off = 32
    end_cmds = 32 + sizeofcmds
    for _ in range(ncmds):
        if off + 8 > end_cmds:
            raise CodeDirectoryError("truncated Mach-O load command header")
        cmd, cmdsize = struct.unpack_from("<II", data, off)
        if cmdsize < 8 or off + cmdsize > end_cmds:
            raise CodeDirectoryError(f"invalid Mach-O load command size {cmdsize} at {off}")

        if cmd == LC_SEGMENT_64:
            if cmdsize < 72:
                raise CodeDirectoryError("truncated LC_SEGMENT_64 load command")
            segname = data[off + 8 : off + 24].split(b"\x00", 1)[0].decode("ascii", "replace")
            if segname == "__LINKEDIT":
                if linkedit is not None:
                    raise CodeDirectoryError("duplicate __LINKEDIT segment")
                _vmaddr, vmsize, fileoff, filesize = struct.unpack_from("<QQQQ", data, off + 24)
                linkedit = {
                    "vmsize": vmsize,
                    "fileoff": fileoff,
                    "filesize": filesize,
                    "vmsize_off": off + 32,
                    "filesize_off": off + 48,
                }
        elif cmd == LC_UUID:
            if cmdsize != 24:
                raise CodeDirectoryError(f"invalid LC_UUID cmdsize {cmdsize}")
            if lc_uuid is not None:
                raise CodeDirectoryError("duplicate LC_UUID load command")
            lc_uuid = {
                "offset": off + 8,
                "length": 16,
                "hex": data[off + 8 : off + 24].hex(),
            }
        elif cmd == LC_CODE_SIGNATURE:
            if cmdsize < 16:
                raise CodeDirectoryError("truncated LC_CODE_SIGNATURE load command")
            if cs_dataoff is not None:
                raise CodeDirectoryError("duplicate LC_CODE_SIGNATURE load command")
            cs_dataoff, cs_datasize = struct.unpack_from("<II", data, off + 8)
            cs_datasize_off = off + 12

        off += cmdsize

    if linkedit is None:
        raise CodeDirectoryError("Mach-O binary is missing __LINKEDIT segment")
    if cs_dataoff is None or cs_datasize is None or cs_datasize_off is None:
        raise CodeDirectoryError("Mach-O binary is unsigned (missing LC_CODE_SIGNATURE)")
    if cs_dataoff + cs_datasize != len(data):
        raise CodeDirectoryError(
            f"LC_CODE_SIGNATURE ({cs_dataoff} + {cs_datasize}) does not end at EOF ({len(data)})"
        )
    if linkedit["fileoff"] + linkedit["filesize"] != len(data):
        raise CodeDirectoryError(
            f"__LINKEDIT ({linkedit['fileoff']} + {linkedit['filesize']}) does not end at EOF ({len(data)})"
        )
    if cs_dataoff < linkedit["fileoff"]:
        raise CodeDirectoryError("LC_CODE_SIGNATURE begins before __LINKEDIT")
    if linkedit["vmsize"] < linkedit["filesize"]:
        raise CodeDirectoryError("__LINKEDIT vmsize is smaller than filesize")

    return {
        "cputype": cputype,
        "cpusubtype": cpusubtype,
        "filetype": filetype,
        "macho_flags": flags,
        "linkedit": linkedit,
        "lc_uuid": lc_uuid,
        "cs_dataoff": cs_dataoff,
        "cs_datasize": cs_datasize,
        "mask_regions": [
            {"field": "linkedit_vmsize", "offset": linkedit["vmsize_off"], "length": 8},
            {"field": "linkedit_filesize", "offset": linkedit["filesize_off"], "length": 8},
            {"field": "code_signature_datasize", "offset": cs_datasize_off, "length": 4},
        ],
    }


def _parse_superblob(cs_bytes: bytes) -> dict[int, bytes]:
    if len(cs_bytes) < 12:
        raise CodeDirectoryError("CodeSignature SuperBlob shorter than 12 bytes")
    sb_magic, sb_len, sb_count = struct.unpack_from(">III", cs_bytes, 0)
    if sb_magic != CSMAGIC_EMBEDDED_SIGNATURE:
        raise CodeDirectoryError(f"unexpected CodeSignature magic {sb_magic:#x}")
    if sb_len > len(cs_bytes) or 12 + sb_count * 8 > sb_len:
        raise CodeDirectoryError("CodeSignature SuperBlob index extends past blob length")

    # Apple codesign zero-pads LC_CODE_SIGNATURE alignment/slack after the SuperBlob.
    trailing = cs_bytes[sb_len:]
    if any(b != 0 for b in trailing):
        raise CodeDirectoryError(
            f"unexpected non-zero trailing bytes after SuperBlob ({len(trailing)} bytes)"
        )

    blobs: dict[int, bytes] = {}
    for i in range(sb_count):
        slot_type, slot_off = struct.unpack_from(">II", cs_bytes, 12 + i * 8)
        if slot_type in blobs:
            raise CodeDirectoryError(f"duplicate CodeSignature SuperBlob slot {slot_type:#x}")
        if slot_off < 12 + sb_count * 8 or slot_off + 8 > sb_len:
            raise CodeDirectoryError(f"blob index {i} offset {slot_off} out of bounds")
        _bmagic, blen = struct.unpack_from(">II", cs_bytes, slot_off)
        if blen < 8 or slot_off + blen > sb_len:
            raise CodeDirectoryError(f"blob index {i} length {blen} out of bounds")
        blobs[slot_type] = cs_bytes[slot_off : slot_off + blen]
    return blobs


def _select_sha256_codedirectory(blobs: dict[int, bytes]) -> bytes:
    """Require a single valid SHA-256 CodeDirectory (reject malformed or extra CDs)."""
    cd_slots = [
        slot
        for slot in blobs
        if slot == CSSLOT_CODEDIRECTORY
        or CSSLOT_ALTERNATE_START <= slot <= CSSLOT_ALTERNATE_END
    ]
    if not cd_slots:
        raise CodeDirectoryError("no CodeDirectory slot found in CodeSignature SuperBlob")

    sha256_cds: list[bytes] = []
    for slot in sorted(cd_slots):
        blob = blobs[slot]
        if len(blob) < 44:
            raise CodeDirectoryError(f"truncated CodeDirectory blob in slot {slot:#x}")
        magic, length = struct.unpack_from(">II", blob, 0)
        if magic != CSMAGIC_CODEDIRECTORY or length != len(blob):
            raise CodeDirectoryError(f"malformed CodeDirectory header in slot {slot:#x}")
        hash_size = blob[36]
        hash_type = blob[37]
        if hash_type == CS_HASHTYPE_SHA256 and hash_size == 32:
            sha256_cds.append(blob)
        else:
            raise CodeDirectoryError(
                f"unexpected non-SHA256 CodeDirectory in slot {slot:#x} (type={hash_type}, size={hash_size})"
            )

    if len(sha256_cds) != 1:
        raise CodeDirectoryError(f"expected exactly 1 SHA-256 CodeDirectory, found {len(sha256_cds)}")
    return sha256_cds[0]


def _read_cstr(blob: bytes, offset: int) -> str:
    if offset == 0:
        return ""
    if offset >= len(blob):
        raise CodeDirectoryError(f"string offset {offset} out of bounds")
    end = blob.find(b"\x00", offset)
    if end == -1:
        raise CodeDirectoryError(f"unterminated string at offset {offset}")
    try:
        return blob[offset:end].decode("utf-8")
    except UnicodeDecodeError as exc:
        raise CodeDirectoryError(f"invalid UTF-8 string at offset {offset}") from exc


def _parse_codedirectory(cd_bytes: bytes) -> dict[str, Any]:
    if len(cd_bytes) < 44:
        raise CodeDirectoryError("CodeDirectory shorter than base 44-byte header")
    (
        magic,
        length,
        version,
        flags,
        hash_offset,
        ident_offset,
        n_special_slots,
        n_code_slots,
        code_limit,
        hash_size,
        hash_type,
        platform,
        page_size_shift,
        _spare2,
    ) = struct.unpack_from(">IIIIIIIIIBBBBI", cd_bytes, 0)

    if magic != CSMAGIC_CODEDIRECTORY or length != len(cd_bytes):
        raise CodeDirectoryError("invalid CodeDirectory header")
    if version < 0x20000:
        raise CodeDirectoryError(f"unsupported CodeDirectory version {version:#x}")
    if hash_type != CS_HASHTYPE_SHA256 or hash_size != 32:
        raise CodeDirectoryError(
            f"expected SHA-256 CodeDirectory (type=2, size=32), got type={hash_type}, size={hash_size}"
        )
    if page_size_shift == 0 or page_size_shift > 20:
        raise CodeDirectoryError(f"unsupported CodeDirectory pageSize shift {page_size_shift}")
    if n_code_slots < 1:
        raise CodeDirectoryError("CodeDirectory has zero code slots")

    header_size = 44
    scatter_offset = 0
    team_offset = 0
    code_limit64 = 0
    exec_seg_base = 0
    exec_seg_limit = 0
    exec_seg_flags = 0
    runtime = 0
    pre_encrypt_offset = 0

    if version >= 0x20100:
        header_size = 48
        if len(cd_bytes) < header_size:
            raise CodeDirectoryError("truncated CodeDirectory v20100 header")
        (scatter_offset,) = struct.unpack_from(">I", cd_bytes, 44)
    if version >= 0x20200:
        header_size = 52
        if len(cd_bytes) < header_size:
            raise CodeDirectoryError("truncated CodeDirectory v20200 header")
        (team_offset,) = struct.unpack_from(">I", cd_bytes, 48)
    if version >= 0x20300:
        header_size = 64
        if len(cd_bytes) < header_size:
            raise CodeDirectoryError("truncated CodeDirectory v20300 header")
        (_spare3, code_limit64) = struct.unpack_from(">IQ", cd_bytes, 52)
    if version >= 0x20400:
        header_size = 88
        if len(cd_bytes) < header_size:
            raise CodeDirectoryError("truncated CodeDirectory v20400 header")
        exec_seg_base, exec_seg_limit, exec_seg_flags = struct.unpack_from(">QQQ", cd_bytes, 64)
    if version >= 0x20500:
        header_size = 96
        if len(cd_bytes) < header_size:
            raise CodeDirectoryError("truncated CodeDirectory v20500 header")
        runtime, pre_encrypt_offset = struct.unpack_from(">II", cd_bytes, 88)

    if scatter_offset != 0:
        raise CodeDirectoryError(
            f"CodeDirectory scatterOffset={scatter_offset} is unsupported (expected 0)"
        )
    if pre_encrypt_offset != 0:
        raise CodeDirectoryError(
            f"CodeDirectory preEncryptOffset={pre_encrypt_offset} is unsupported (expected 0)"
        )

    effective_code_limit = (
        code_limit64 if (version >= 0x20300 and code_limit64 != 0) else code_limit
    )

    special_start = hash_offset - n_special_slots * hash_size
    code_end = hash_offset + n_code_slots * hash_size
    if special_start < header_size or code_end > len(cd_bytes):
        raise CodeDirectoryError(
            "CodeDirectory hash slots overlap header or extend outside CodeDirectory"
        )

    zero_hash = b"\x00" * hash_size
    special_slots: dict[str, str] = {}
    for s in range(1, n_special_slots + 1):
        slot_bytes = cd_bytes[hash_offset - s * hash_size : hash_offset - (s - 1) * hash_size]
        if slot_bytes != zero_hash:
            special_slots[str(-s)] = slot_bytes.hex()

    code_page_hashes: list[str] = []
    for i in range(n_code_slots):
        h = cd_bytes[hash_offset + i * hash_size : hash_offset + (i + 1) * hash_size]
        code_page_hashes.append(h.hex())

    cdhash_sha256 = _sha256_hex(cd_bytes)
    return {
        "cdhash": cdhash_sha256[:40],
        "cdhash_sha256": cdhash_sha256,
        "identifier": _read_cstr(cd_bytes, ident_offset),
        "team_id": _read_cstr(cd_bytes, team_offset),
        "header": {
            "version": version,
            "flags": flags,
            "hash_type": hash_type,
            "hash_size": hash_size,
            "platform": platform,
            "page_size_shift": page_size_shift,
            "page_size_bytes": 1 << page_size_shift,
            "code_limit": effective_code_limit,
            "exec_seg_base": exec_seg_base,
            "exec_seg_limit": exec_seg_limit,
            "exec_seg_flags": exec_seg_flags,
            "runtime": runtime,
        },
        "special_slots": special_slots,
        "code_page_hashes": code_page_hashes,
    }


def _resolve_app_executable(app_dir: Path) -> tuple[Path, bytes, dict[str, Any]]:
    """Read Contents/Info.plist once and safely resolve Contents/MacOS/<CFBundleExecutable>."""
    info_plist_path = app_dir / "Contents" / "Info.plist"
    if not info_plist_path.is_file():
        raise CodeDirectoryError(f"missing Contents/Info.plist in {app_dir}")
    info_bytes = info_plist_path.read_bytes()
    try:
        info_obj = plistlib.loads(info_bytes)
    except Exception as exc:
        raise CodeDirectoryError(f"malformed Contents/Info.plist: {exc}") from exc
    if not isinstance(info_obj, dict):
        raise CodeDirectoryError("Contents/Info.plist root must be a dictionary")

    exec_name = info_obj.get("CFBundleExecutable")
    if (
        not isinstance(exec_name, str)
        or not exec_name
        or "/" in exec_name
        or "\\" in exec_name
        or exec_name in (".", "..")
    ):
        raise CodeDirectoryError(f"invalid CFBundleExecutable {exec_name!r}")

    macos_dir = (app_dir / "Contents" / "MacOS").resolve()
    exec_path = (macos_dir / exec_name).resolve()
    if exec_path.parent != macos_dir or not exec_path.is_file():
        raise CodeDirectoryError(f"bundle executable escapes Contents/MacOS or is missing: {exec_name!r}")
    return exec_path, info_bytes, info_obj


def _extract_bundle_templates(
    app_dir: Path,
    info_bytes: bytes,
    info_obj: dict[str, Any],
    special_slots: dict[str, str],
) -> dict[str, Any]:
    contents = app_dir / "Contents"
    info_sha256 = _sha256_hex(info_bytes)
    if special_slots.get("-1") != info_sha256:
        raise CodeDirectoryError(
            "Contents/Info.plist SHA-256 does not match CodeDirectory special slot -1"
        )

    bundle_id = info_obj.get("CFBundleIdentifier")
    if not isinstance(bundle_id, str) or not BUNDLE_ID_RE.match(bundle_id):
        raise CodeDirectoryError(f"invalid CFBundleIdentifier {bundle_id!r}")

    if info_bytes.startswith(b"bplist00"):
        raise CodeDirectoryError(
            "binary Contents/Info.plist is unsupported; serialize as XML plist (`plutil -convert xml1`)"
        )

    pattern = re.compile(
        rb"(<key>CFBundleIdentifier</key>\s*<string>)("
        + re.escape(bundle_id.encode("ascii"))
        + rb")(</string>)"
    )
    matches = list(pattern.finditer(info_bytes))
    if len(matches) != 1:
        raise CodeDirectoryError(
            f"expected exactly 1 XML CFBundleIdentifier entry in Info.plist, found {len(matches)}"
        )
    m = matches[0]
    info_prefix = info_bytes[: m.start(2)]
    info_suffix = info_bytes[m.end(2) :]

    code_res_path = contents / "_CodeSignature" / "CodeResources"
    code_resources: dict[str, Any]
    if code_res_path.is_file():
        res_bytes = code_res_path.read_bytes()
        res_sha256 = _sha256_hex(res_bytes)
        if special_slots.get("-3") != res_sha256:
            raise CodeDirectoryError(
                "Contents/_CodeSignature/CodeResources SHA-256 does not match CodeDirectory special slot -3"
            )
        profile_path = contents / "embedded.provisionprofile"
        if profile_path.is_file():
            profile_b64 = base64.b64encode(
                hashlib.sha256(profile_path.read_bytes()).digest()
            ).decode("ascii")
            needle = profile_b64.encode("ascii")
            first = res_bytes.find(needle)
            if first == -1 or res_bytes.find(needle, first + 1) != -1:
                raise CodeDirectoryError(
                    "expected embedded.provisionprofile SHA-256 base64 to appear once in CodeResources"
                )
            code_resources = {
                "mode": "provisionprofile_template",
                "profile_hash_b64": profile_b64,
                "prefix_sha256": _sha256_hex(res_bytes[:first]),
                "suffix_sha256": _sha256_hex(res_bytes[first + len(needle) :]),
                "prefix_len": first,
                "suffix_len": len(res_bytes) - (first + len(needle)),
            }
        else:
            code_resources = {
                "mode": "exact",
                "sha256": res_sha256,
            }
    else:
        if "-3" in special_slots:
            raise CodeDirectoryError("CodeDirectory has slot -3 but CodeResources file is missing")
        code_resources = {"mode": "absent"}

    return {
        "bundle_id": bundle_id,
        "info_plist": {
            "prefix_sha256": _sha256_hex(info_prefix),
            "suffix_sha256": _sha256_hex(info_suffix),
            "prefix_len": len(info_prefix),
            "suffix_len": len(info_suffix),
        },
        "code_resources": code_resources,
    }


def extract_build_rule(target: Path) -> dict[str, Any]:
    """Extract a canonical CodeDirectory build rule from a signed Mach-O or .app."""
    if not target.exists():
        raise CodeDirectoryError(f"path does not exist: {target}")

    is_app = target.is_dir() and (target / "Contents" / "Info.plist").is_file()
    if target.is_dir() and not is_app:
        raise CodeDirectoryError(f"directory is not a macOS .app bundle: {target}")

    info_bytes: bytes | None = None
    info_obj: dict[str, Any] | None = None
    if is_app:
        exec_path, info_bytes, info_obj = _resolve_app_executable(target)
    else:
        exec_path = target

    data = exec_path.read_bytes()
    macho = _parse_macho_64(data)
    cs_bytes = data[macho["cs_dataoff"] : macho["cs_dataoff"] + macho["cs_datasize"]]
    blobs = _parse_superblob(cs_bytes)
    cd_bytes = _select_sha256_codedirectory(blobs)
    cd = _parse_codedirectory(cd_bytes)

    page_size = cd["header"]["page_size_bytes"]
    code_limit = cd["header"]["code_limit"]
    if code_limit != macho["cs_dataoff"]:
        raise CodeDirectoryError(
            f"CodeDirectory codeLimit ({code_limit}) does not equal LC_CODE_SIGNATURE dataoff ({macho['cs_dataoff']})"
        )
    if macho["linkedit"]["vmsize"] % page_size != 0:
        raise CodeDirectoryError(
            f"__LINKEDIT vmsize ({macho['linkedit']['vmsize']}) is not aligned to page size ({page_size})"
        )

    # Enforce strict allowlist of special slots so extra constraints/slots cannot be smuggled.
    allowed_slots = ALLOWED_SPECIAL_SLOTS_APP if is_app else ALLOWED_SPECIAL_SLOTS_MACHO
    unexpected_slots = sorted(set(cd["special_slots"].keys()) - allowed_slots)
    if unexpected_slots:
        raise CodeDirectoryError(
            f"unsupported CodeDirectory special slot(s) present: {', '.join(unexpected_slots)}"
        )

    # Verify every code page in the executable matches the CodeDirectory.
    expected_pages = (code_limit + page_size - 1) // page_size
    if expected_pages != len(cd["code_page_hashes"]):
        raise CodeDirectoryError(
            f"code slot count mismatch: expected {expected_pages}, got {len(cd['code_page_hashes'])}"
        )
    for page_idx, expected_hash in enumerate(cd["code_page_hashes"]):
        start = page_idx * page_size
        end = min(start + page_size, code_limit)
        actual_hash = _sha256_hex(data[start:end])
        if actual_hash != expected_hash:
            raise CodeDirectoryError(
                f"executable page {page_idx} hash mismatch: expected {expected_hash}, got {actual_hash}"
            )

    page0 = bytearray(data[0 : min(page_size, code_limit)])
    mask_regions = sorted(macho["mask_regions"], key=lambda r: r["offset"])
    for region in mask_regions:
        off = region["offset"]
        length = region["length"]
        if off < 0 or off + length > len(page0):
            raise CodeDirectoryError(
                f"masked Mach-O field {region['field']} ({off}..{off + length}) lies outside page 0 ({len(page0)} bytes)"
            )
        page0[off : off + length] = b"\x00" * length

    masked_page0_sha256 = _sha256_hex(bytes(page0))

    lc_uuid = macho["lc_uuid"]
    masked_page0_without_uuid_sha256: str | None = None
    if lc_uuid is not None:
        uoff = lc_uuid["offset"]
        ulen = lc_uuid["length"]
        if uoff < 0 or uoff + ulen > len(page0):
            raise CodeDirectoryError("LC_UUID lies outside page 0")
        page0_no_uuid = bytearray(page0)
        page0_no_uuid[uoff : uoff + ulen] = b"\x00" * ulen
        masked_page0_without_uuid_sha256 = _sha256_hex(bytes(page0_no_uuid))

    # Verify XML (slot -5) and DER (slot -7) entitlements together to prevent
    # XML-only bypasses and XML/DER parser differentials.
    xml_blob = blobs.get(CSSLOT_ENTITLEMENTS)
    der_blob = blobs.get(CSSLOT_DER_ENTITLEMENTS)
    slot_minus5 = cd["special_slots"].get("-5")
    slot_minus7 = cd["special_slots"].get("-7")

    if (slot_minus5 is not None) != (xml_blob is not None):
        raise CodeDirectoryError("mismatch between CodeDirectory slot -5 and XML entitlements blob presence")
    if (slot_minus7 is not None) != (der_blob is not None):
        raise CodeDirectoryError("mismatch between CodeDirectory slot -7 and DER entitlements blob presence")
    if (slot_minus5 is not None) != (slot_minus7 is not None):
        raise CodeDirectoryError(
            "XML entitlements (slot -5) and DER entitlements (slot -7) must either both be present or both be absent; sign with --generate-entitlement-der"
        )

    der_entitlements: list[dict[str, Any]] | None = None
    if slot_minus7 is not None and der_blob is not None and slot_minus5 is not None and xml_blob is not None:
        if _sha256_hex(xml_blob) != slot_minus5:
            raise CodeDirectoryError("XML entitlements blob SHA-256 does not match CodeDirectory slot -5")
        if _sha256_hex(der_blob) != slot_minus7:
            raise CodeDirectoryError("DER entitlements blob SHA-256 does not match CodeDirectory slot -7")
        xml_dict = parse_xml_entitlements(xml_blob)
        der_entitlements, der_dict = parse_der_entitlements(der_blob)
        if not _exact_typed_equal(xml_dict, der_dict):
            raise CodeDirectoryError("XML entitlements (slot -5) and DER entitlements (slot -7) disagree")

    bundle_info: dict[str, Any] | None = None
    if is_app:
        assert info_bytes is not None and info_obj is not None
        bundle_info = _extract_bundle_templates(target, info_bytes, info_obj, cd["special_slots"])
        if cd["identifier"] != bundle_info["bundle_id"]:
            raise CodeDirectoryError(
                f"CodeDirectory identifier {cd['identifier']!r} does not match Info.plist CFBundleIdentifier {bundle_info['bundle_id']!r}"
            )

    app_id: str | None = None
    ent_team_id: str | None = None
    keychain_groups: list[str] | None = None
    if der_entitlements is not None:
        for entry in der_entitlements:
            if entry["key"] == "com.apple.application-identifier":
                app_id = entry["value_utf8"]
            elif entry["key"] == "com.apple.developer.team-identifier":
                ent_team_id = entry["value_utf8"]
            elif entry["key"] == "keychain-access-groups":
                keychain_groups = entry["value_list"]

    if cd["team_id"]:
        if ent_team_id is not None and ent_team_id != cd["team_id"]:
            raise CodeDirectoryError(
                f"DER team-identifier {ent_team_id!r} does not match CodeDirectory team_id {cd['team_id']!r}"
            )
        if app_id is not None and not app_id.startswith(cd["team_id"] + "."):
            raise CodeDirectoryError(
                f"DER application-identifier {app_id!r} does not start with CodeDirectory team_id {cd['team_id']!r}"
            )
        if keychain_groups is not None:
            for group in keychain_groups:
                if not group.startswith(cd["team_id"] + "."):
                    raise CodeDirectoryError(
                        f"DER keychain-access-groups entry {group!r} does not start with CodeDirectory team_id {cd['team_id']!r}"
                    )

    if is_app and app_id is not None and bundle_info is not None:
        expected_suffix = "." + bundle_info["bundle_id"]
        if not app_id.endswith(expected_suffix):
            raise CodeDirectoryError(
                f"application-identifier {app_id!r} does not end with bundle id {expected_suffix!r}"
            )

    pages_after_page0 = cd["code_page_hashes"][1:]
    return {
        "schema_version": SCHEMA_VERSION,
        "bundle_kind": "app" if is_app else "macho",
        "cdhash": cd["cdhash"],
        "cdhash_sha256": cd["cdhash_sha256"],
        "identifier": cd["identifier"],
        "team_id": cd["team_id"],
        "application_identifier": app_id,
        "macho": {
            "cputype": macho["cputype"],
            "cpusubtype": macho["cpusubtype"],
            "filetype": macho["filetype"],
            "flags": macho["macho_flags"],
        },
        "lc_uuid": lc_uuid,
        "codedirectory_header": cd["header"],
        "page0": {
            "length": len(page0),
            "mask_regions": mask_regions,
            "masked_sha256": masked_page0_sha256,
            "masked_without_uuid_sha256": masked_page0_without_uuid_sha256,
        },
        "code_pages_after_page0_sha256": _sha256_hex(
            "\n".join(pages_after_page0).encode("ascii")
        ),
        "code_page_count": len(cd["code_page_hashes"]),
        "code_page_hashes_after_page0": pages_after_page0,
        "der_entitlements": der_entitlements,
        "bundle": bundle_info,
    }


def _require_type(obj: Any, expected: type, label: str) -> Any:
    if type(obj) is not expected:
        raise CodeDirectoryError(f"{label} must be {expected.__name__}, got {type(obj).__name__}")
    return obj


def validate_build_rule(rule: Any, label: str = "build rule") -> dict[str, Any]:
    """Validate structure and internal consistency of a build-rule dict."""
    if not isinstance(rule, dict):
        raise CodeDirectoryError(f"{label} must be a JSON object")
    if rule.get("schema_version") != SCHEMA_VERSION:
        raise CodeDirectoryError(
            f"{label}: unsupported schema_version {rule.get('schema_version')!r}"
        )

    bundle_kind = rule.get("bundle_kind")
    if bundle_kind not in ("macho", "app"):
        raise CodeDirectoryError(f"{label}: invalid bundle_kind {bundle_kind!r}")

    for field, pattern in (("cdhash", HEX40_RE), ("cdhash_sha256", HEX64_RE)):
        val = _require_type(rule.get(field), str, f"{label}.{field}")
        if not pattern.match(val):
            raise CodeDirectoryError(f"{label}.{field} is malformed")
    if not rule["cdhash_sha256"].startswith(rule["cdhash"]):
        raise CodeDirectoryError(f"{label}: cdhash is not the 20-byte prefix of cdhash_sha256")

    _require_type(rule.get("identifier"), str, f"{label}.identifier")
    _require_type(rule.get("team_id"), str, f"{label}.team_id")

    macho = _require_type(rule.get("macho"), dict, f"{label}.macho")
    for k in ("cputype", "cpusubtype", "filetype", "flags"):
        _require_type(macho.get(k), int, f"{label}.macho.{k}")

    lc_uuid = rule.get("lc_uuid")
    if lc_uuid is not None:
        _require_type(lc_uuid, dict, f"{label}.lc_uuid")
        _require_type(lc_uuid.get("offset"), int, f"{label}.lc_uuid.offset")
        if lc_uuid.get("length") != 16:
            raise CodeDirectoryError(f"{label}.lc_uuid.length must be 16")
        hex_val = _require_type(lc_uuid.get("hex"), str, f"{label}.lc_uuid.hex")
        if not HEX32_RE.match(hex_val):
            raise CodeDirectoryError(f"{label}.lc_uuid.hex is malformed")

    hdr = _require_type(rule.get("codedirectory_header"), dict, f"{label}.codedirectory_header")
    for k in (
        "version",
        "flags",
        "hash_type",
        "hash_size",
        "platform",
        "page_size_shift",
        "page_size_bytes",
        "code_limit",
        "exec_seg_base",
        "exec_seg_limit",
        "exec_seg_flags",
        "runtime",
    ):
        _require_type(hdr.get(k), int, f"{label}.codedirectory_header.{k}")

    page0 = _require_type(rule.get("page0"), dict, f"{label}.page0")
    _require_type(page0.get("length"), int, f"{label}.page0.length")
    mask_regions = _require_type(page0.get("mask_regions"), list, f"{label}.page0.mask_regions")
    expected_fields = {"linkedit_vmsize", "linkedit_filesize", "code_signature_datasize"}
    seen_fields: set[str] = set()
    for r in mask_regions:
        _require_type(r, dict, f"{label}.page0.mask_regions[]")
        f = _require_type(r.get("field"), str, f"{label}.page0.mask_regions[].field")
        _require_type(r.get("offset"), int, f"{label}.page0.mask_regions[].offset")
        _require_type(r.get("length"), int, f"{label}.page0.mask_regions[].length")
        seen_fields.add(f)
    if seen_fields != expected_fields or len(mask_regions) != 3:
        raise CodeDirectoryError(f"{label}.page0.mask_regions must contain exactly the 3 signature size fields")

    ms = _require_type(page0.get("masked_sha256"), str, f"{label}.page0.masked_sha256")
    if not HEX64_RE.match(ms):
        raise CodeDirectoryError(f"{label}.page0.masked_sha256 is malformed")
    ms_no_uuid = page0.get("masked_without_uuid_sha256")
    if ms_no_uuid is not None:
        _require_type(ms_no_uuid, str, f"{label}.page0.masked_without_uuid_sha256")
        if not HEX64_RE.match(ms_no_uuid):
            raise CodeDirectoryError(f"{label}.page0.masked_without_uuid_sha256 is malformed")

    page_count = _require_type(rule.get("code_page_count"), int, f"{label}.code_page_count")
    if page_count < 1:
        raise CodeDirectoryError(f"{label}.code_page_count must be >= 1")
    pages = _require_type(
        rule.get("code_page_hashes_after_page0"),
        list,
        f"{label}.code_page_hashes_after_page0",
    )
    if len(pages) != page_count - 1:
        raise CodeDirectoryError(
            f"{label}: code_page_hashes_after_page0 length ({len(pages)}) != code_page_count - 1 ({page_count - 1})"
        )
    for idx, h in enumerate(pages, start=1):
        if type(h) is not str or not HEX64_RE.match(h):
            raise CodeDirectoryError(f"{label}: malformed page {idx} hash")
    digest_field = _require_type(
        rule.get("code_pages_after_page0_sha256"),
        str,
        f"{label}.code_pages_after_page0_sha256",
    )
    expected_digest = _sha256_hex("\n".join(pages).encode("ascii"))
    if digest_field != expected_digest:
        raise CodeDirectoryError(
            f"{label}: code_pages_after_page0_sha256 does not match code_page_hashes_after_page0"
        )

    der_ent = rule.get("der_entitlements")
    if der_ent is not None:
        _require_type(der_ent, list, f"{label}.der_entitlements")
        seen_ent_keys: set[str] = set()
        for e in der_ent:
            _require_type(e, dict, f"{label}.der_entitlements[]")
            k = _require_type(e.get("key"), str, f"{label}.der_entitlements[].key")
            if k in seen_ent_keys:
                raise CodeDirectoryError(f"{label}: duplicate entitlement key {k!r}")
            seen_ent_keys.add(k)
            if k not in SIGNER_VARIABLE_ENTITLEMENT_KEYS:
                vhex = _require_type(
                    e.get("value_der_hex"), str, f"{label}.der_entitlements[{k!r}].value_der_hex"
                )
                try:
                    bytes.fromhex(vhex)
                except ValueError as exc:
                    raise CodeDirectoryError(
                        f"{label}.der_entitlements[{k!r}].value_der_hex is invalid hex"
                    ) from exc

    bundle = rule.get("bundle")
    if bundle_kind == "app":
        _require_type(bundle, dict, f"{label}.bundle")
        bid = _require_type(bundle.get("bundle_id"), str, f"{label}.bundle.bundle_id")
        if not BUNDLE_ID_RE.match(bid):
            raise CodeDirectoryError(f"{label}.bundle.bundle_id is malformed")
        ip = _require_type(bundle.get("info_plist"), dict, f"{label}.bundle.info_plist")
        for k in ("prefix_sha256", "suffix_sha256"):
            v = _require_type(ip.get(k), str, f"{label}.bundle.info_plist.{k}")
            if not HEX64_RE.match(v):
                raise CodeDirectoryError(f"{label}.bundle.info_plist.{k} is malformed")
        for k in ("prefix_len", "suffix_len"):
            _require_type(ip.get(k), int, f"{label}.bundle.info_plist.{k}")
        cr = _require_type(bundle.get("code_resources"), dict, f"{label}.bundle.code_resources")
        mode = cr.get("mode")
        if mode not in ("absent", "exact", "provisionprofile_template"):
            raise CodeDirectoryError(f"{label}.bundle.code_resources.mode invalid: {mode!r}")
    elif bundle is not None:
        raise CodeDirectoryError(f"{label}: macho rule must have bundle=null")

    return rule


def load_rule_or_extract(path: Path) -> dict[str, Any]:
    if not path.exists():
        raise CodeDirectoryError(f"path does not exist: {path}")
    if path.is_file() and path.suffix == ".json":
        try:
            doc = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise CodeDirectoryError(f"failed to load build-rule JSON {path}: {exc}") from exc
        return validate_build_rule(doc, label=str(path))
    return validate_build_rule(extract_build_rule(path), label=str(path))


def compare_build_rules(
    approved: dict[str, Any],
    candidate: dict[str, Any],
    *,
    allow_adhoc_flag: bool = False,
    ignore_uuid: bool = False,
) -> dict[str, Any]:
    """Compare a candidate build rule against an approved build rule."""
    validate_build_rule(approved, label="approved")
    validate_build_rule(candidate, label="candidate")

    mismatches: list[str] = []

    if approved["bundle_kind"] != candidate["bundle_kind"]:
        mismatches.append(
            f"bundle_kind mismatch: approved={approved['bundle_kind']!r}, candidate={candidate['bundle_kind']!r}"
        )

    if approved["macho"] != candidate["macho"]:
        mismatches.append(
            f"Mach-O header mismatch: approved={approved['macho']}, candidate={candidate['macho']}"
        )

    ah = approved["codedirectory_header"]
    ch = candidate["codedirectory_header"]
    for field in (
        "version",
        "hash_type",
        "hash_size",
        "platform",
        "page_size_shift",
        "page_size_bytes",
        "code_limit",
        "exec_seg_base",
        "exec_seg_limit",
        "exec_seg_flags",
        "runtime",
    ):
        if ah.get(field) != ch.get(field):
            mismatches.append(
                f"codedirectory_header.{field} mismatch: approved={ah.get(field)!r}, candidate={ch.get(field)!r}"
            )

    a_flags = ah["flags"]
    c_flags = ch["flags"]
    if allow_adhoc_flag:
        a_flags &= ~CS_ADHOC
        c_flags &= ~CS_ADHOC
    if a_flags != c_flags:
        mismatches.append(
            f"codedirectory_header.flags mismatch: approved={ah['flags']:#x}, candidate={ch['flags']:#x}"
        )

    ap0 = approved["page0"]
    cp0 = candidate["page0"]
    if ap0["length"] != cp0["length"] or ap0["mask_regions"] != cp0["mask_regions"]:
        mismatches.append("page 0 length or masked field offsets mismatch")
    elif ignore_uuid:
        a_u = approved.get("lc_uuid")
        c_u = candidate.get("lc_uuid")
        if (a_u is None) != (c_u is None):
            mismatches.append("LC_UUID presence mismatch")
        elif a_u is not None and c_u is not None:
            if a_u["offset"] != c_u["offset"]:
                mismatches.append(
                    f"LC_UUID offset mismatch: approved={a_u['offset']}, candidate={c_u['offset']}"
                )
            elif ap0.get("masked_without_uuid_sha256") != cp0.get("masked_without_uuid_sha256"):
                mismatches.append("masked page 0 (excluding LC_UUID) SHA-256 mismatch")
        elif ap0["masked_sha256"] != cp0["masked_sha256"]:
            mismatches.append("masked page 0 SHA-256 mismatch")
    elif ap0["masked_sha256"] != cp0["masked_sha256"]:
        mismatches.append(
            f"masked page 0 SHA-256 mismatch: approved={ap0['masked_sha256']}, candidate={cp0['masked_sha256']}"
        )

    if approved["code_page_count"] != candidate["code_page_count"]:
        mismatches.append(
            f"code_page_count mismatch: approved={approved['code_page_count']}, candidate={candidate['code_page_count']}"
        )
    elif approved["code_page_hashes_after_page0"] != candidate["code_page_hashes_after_page0"]:
        for idx, (ha, hc) in enumerate(
            zip(
                approved["code_page_hashes_after_page0"],
                candidate["code_page_hashes_after_page0"],
                strict=True,
            ),
            start=1,
        ):
            if ha != hc:
                mismatches.append(f"code page {idx} hash mismatch: approved={ha}, candidate={hc}")
                break

    a_ent = approved["der_entitlements"]
    c_ent = candidate["der_entitlements"]
    if (a_ent is None) != (c_ent is None):
        mismatches.append(
            f"der_entitlements presence mismatch: approved={a_ent is not None}, candidate={c_ent is not None}"
        )
    elif a_ent is not None and c_ent is not None:
        a_keys = [e["key"] for e in a_ent]
        c_keys = [e["key"] for e in c_ent]
        if a_keys != c_keys:
            mismatches.append(
                f"der_entitlements keys/order mismatch: approved={a_keys}, candidate={c_keys}"
            )
        else:
            for ae, ce in zip(a_ent, c_ent, strict=True):
                key = ae["key"]
                if key in SIGNER_VARIABLE_ENTITLEMENT_KEYS:
                    continue
                if ae.get("value_der_hex") != ce.get("value_der_hex"):
                    mismatches.append(f"der_entitlements[{key!r}] value mismatch")

    if approved["bundle_kind"] == "app" and candidate["bundle_kind"] == "app":
        ab = approved["bundle"]
        cb = candidate["bundle"]
        if ab["info_plist"] != cb["info_plist"]:
            mismatches.append("Info.plist template mismatch outside CFBundleIdentifier")
        ar = ab["code_resources"]
        cr = cb["code_resources"]
        if ar["mode"] != cr["mode"]:
            mismatches.append(
                f"CodeResources mode mismatch: approved={ar['mode']!r}, candidate={cr['mode']!r}"
            )
        elif ar["mode"] == "exact":
            if ar.get("sha256") != cr.get("sha256"):
                mismatches.append("CodeResources exact SHA-256 mismatch")
        elif ar["mode"] == "provisionprofile_template":
            if not isinstance(cr.get("profile_hash_b64"), str) or not PROFILE_HASH_B64_RE.match(
                cr["profile_hash_b64"]
            ):
                mismatches.append("candidate CodeResources profile_hash_b64 is malformed")
            for k in ("prefix_sha256", "suffix_sha256", "prefix_len", "suffix_len"):
                if ar.get(k) != cr.get(k):
                    mismatches.append(f"CodeResources template {k} mismatch")

    return {
        "matched": len(mismatches) == 0,
        "approved_cdhash": approved["cdhash"],
        "approved_cdhash_sha256": approved["cdhash_sha256"],
        "candidate_cdhash": candidate["cdhash"],
        "candidate_cdhash_sha256": candidate["cdhash_sha256"],
        "approved_identifier": approved["identifier"],
        "candidate_identifier": candidate["identifier"],
        "approved_team_id": approved["team_id"],
        "candidate_team_id": candidate["team_id"],
        "mismatches": mismatches,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Extract and compare devproof macOS Mach-O CodeDirectory build rules."
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_extract = sub.add_parser(
        "extract", help="Extract build-rule JSON from a signed Mach-O or single-executable .app"
    )
    p_extract.add_argument("target", type=Path)
    p_extract.add_argument(
        "--out", type=Path, default=None, help="Write JSON to file instead of stdout"
    )

    p_compare = sub.add_parser(
        "compare",
        help="Compare a candidate binary/.app/rule JSON against an approved build rule",
    )
    p_compare.add_argument("approved", type=Path)
    p_compare.add_argument("candidate", type=Path)
    p_compare.add_argument(
        "--allow-adhoc-flag",
        action="store_true",
        help="Ignore the CS_ADHOC (0x2) CodeDirectory flag when comparing an ad-hoc local build to a signed release",
    )
    p_compare.add_argument(
        "--ignore-uuid",
        action="store_true",
        help="Also mask the 16-byte Mach-O LC_UUID on page 0 (for cross-host debug-enabled rebuilds where Apple ld hashes host N_OSO paths into LC_UUID before strip)",
    )

    args = parser.parse_args(argv)
    try:
        if args.command == "extract":
            rule = extract_build_rule(args.target)
            rendered = json.dumps(rule, indent=2, sort_keys=True) + "\n"
            if args.out is not None:
                args.out.parent.mkdir(parents=True, exist_ok=True)
                args.out.write_text(rendered, encoding="utf-8")
            else:
                sys.stdout.write(rendered)
            return 0

        if args.command == "compare":
            approved = load_rule_or_extract(args.approved)
            candidate = load_rule_or_extract(args.candidate)
            report = compare_build_rules(
                approved,
                candidate,
                allow_adhoc_flag=args.allow_adhoc_flag,
                ignore_uuid=args.ignore_uuid,
            )
            sys.stdout.write(json.dumps(report, indent=2, sort_keys=True) + "\n")
            return 0 if report["matched"] else 1
    except CodeDirectoryError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    return 2


if __name__ == "__main__":
    sys.exit(main())
