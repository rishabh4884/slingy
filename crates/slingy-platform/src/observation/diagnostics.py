# The trusted bootstrap has read this wrapper, but no project source yet.
# Import interpreter helpers before allowing packages from the held library.
_boot = sys.modules['__main__']
_library, _take = _boot.library, _boot.take
if _library:
    if sys.path.pop() != _library:
        raise SystemExit(1)
_events = take_observation_fd()
_stat, _write = os.fstat, os.write
_pipe = _stat(_events)

try:
    import opcode
    _import_name = opcode.opmap.get('IMPORT_NAME')
    _import_from = opcode.opmap.get('IMPORT_FROM')
except ImportError:
    # Diagnostics can be unavailable on a reduced interpreter installation.
    _import_name = _import_from = None


def import_failure(error, names, library, script, missing=ModuleNotFoundError,
                   base=ImportError, type=type, str=str, bytes=bytes, len=len):
    # Do not turn a custom exception or an explicit raise into advice to
    # install a package. Check the instruction that actually failed.
    if type(error) is not missing and type(error) is not base:
        return
    target = error.name
    if type(target) is not str or len(target) > 256:
        return
    slot = names.index(target) if target in names else None
    tb = error.__traceback__
    for _ in range(64):
        if tb.tb_next is None:
            break
        tb = tb.tb_next
    else:
        return
    code = tb.tb_frame.f_code
    offset = tb.tb_lasti
    if offset < 0 or offset >= len(code.co_code):
        return
    op = code.co_code[offset]
    if type(error) is missing and op == _import_name:
        kind = 1
    elif type(error) is base and op == _import_from:
        kind = 2
    else:
        return

    if code.co_filename == script:
        if slot is None:
            return
        detail = tb.tb_lineno
    elif library and kind == 1:
        # Only identify the file containing the failed import. The
        # controller checks the wheel owner at that exact location.
        detail = 0 if slot is None else slot + 1
        for slot, name in enumerate(names):
            stem = library + '/' + name.replace('.', '/')
            if code.co_filename == stem + '.py':
                kind = 3
                break
            if code.co_filename == stem + '/__init__.py':
                kind = 4
                break
        else:
            return
    else:
        return
    # Send the kind and two fixed-width integers. Never send traceback or exception
    # text, paths, source lines, or names obtained from project code.
    return b'IMP1' + bytes([kind]) + slot.to_bytes(2, 'big') + detail.to_bytes(4, 'big')


if _library:
    sys.path.append(_library)
_names = read_modules(_take)
_size = int.from_bytes(_take(4), 'big')
if _size > 1 << 20:
    raise SystemExit(1)
_script = sys.argv[0]
_code = compile(_take(_size), _script, 'exec')
_before = snapshot(_names, _library)
_trace, _profile = sys.gettrace, sys.getprofile
_monitor = getattr(getattr(sys, 'monitoring', None), 'get_events', None)
_tools = range(6)
_failure = None
try:
    exec(_code, {'__name__': '__main__', '__file__': _script})
except ImportError as _exc:
    _failure = _exc
    raise
finally:
    # Keep the original script outcome. A closed pipe, debugging hooks,
    # or uncertain metadata can leave the diagnostic unavailable.
    try:
        _skip = _trace() is not None or _profile() is not None
        if not _skip and _monitor is not None:
            for _tool in _tools:
                if _monitor(_tool):
                    _skip = True
                    break
        if not _skip:
            _end = _stat(_events)
            if (_pipe.st_dev, _pipe.st_ino) == (_end.st_dev, _end.st_ino):
                if _failure is None:
                    report_modules(_events, _names, _before, _library)
                else:
                    _message = import_failure(_failure, _names, _library, _script)
                    if _message is not None:
                        _write(_events, _message)
    except BaseException:
        pass
