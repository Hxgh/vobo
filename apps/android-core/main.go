package main

/*
#include <stdint.h>
#include <stdlib.h>

typedef const char vobo_char;
typedef int (*vobo_protect_fn)(int fd);
typedef int (*vobo_pkg_fn)(int proto, const char* src_ip, int src_port, const char* dst_ip, int dst_port, char* out_buf, int out_cap, uint32_t* out_uid);

static inline int vobo_call_protect(vobo_protect_fn fn, int fd) {
    return fn ? fn(fd) : 0;
}

static inline int vobo_call_pkg(
    vobo_pkg_fn fn,
    int proto,
    const char* src_ip,
    int src_port,
    const char* dst_ip,
    int dst_port,
    char* out_buf,
    int out_cap,
    uint32_t* out_uid
) {
    return fn ? fn(proto, src_ip, src_port, dst_ip, dst_port, out_buf, out_cap, out_uid) : -1;
}
*/
import "C"

import (
	"errors"
	"fmt"
	"net/netip"
	"os"
	"strings"
	"sync"
	"syscall"
	"unsafe"

	"github.com/metacubex/mihomo/component/dialer"
	"github.com/metacubex/mihomo/component/process"
	"github.com/metacubex/mihomo/config"
	"github.com/metacubex/mihomo/constant"
	"github.com/metacubex/mihomo/constant/features"
	"github.com/metacubex/mihomo/dns"
	"github.com/metacubex/mihomo/hub"
	"github.com/metacubex/mihomo/hub/executor"
	"github.com/metacubex/mihomo/hub/route"
	"github.com/metacubex/mihomo/listener"
	LC "github.com/metacubex/mihomo/listener/config"
	"github.com/metacubex/mihomo/ntp/ntp"
	"github.com/metacubex/mihomo/tunnel"
	"github.com/metacubex/mihomo/tunnel/statistic"
)

var (
	lifecycleMu   sync.Mutex
	cbMu          sync.RWMutex
	protectFn     C.vobo_protect_fn
	pkgFn         C.vobo_pkg_fn
	activeDupedFd = -1
)

func recoverError(out **C.char) {
	if recover() != nil {
		*out = C.CString("engine panic")
	}
}

func cErr(err error) *C.char {
	if err == nil {
		return nil
	}
	return C.CString(err.Error())
}

//export VoboVersion
func VoboVersion() (result *C.char) {
	defer recoverError(&result)
	tags := strings.Join(features.Tags(), ",")
	return C.CString(fmt.Sprintf("%s [%s]", constant.Version, tags))
}

//export VoboFreeString
func VoboFreeString(s *C.char) {
	defer func() { _ = recover() }()
	if s != nil {
		C.free(unsafe.Pointer(s))
	}
}

//export VoboSetHomeDir
func VoboSetHomeDir(dir *C.vobo_char) (result *C.char) {
	defer recoverError(&result)
	if dir == nil {
		return cErr(errors.New("home dir is null"))
	}
	goDir := C.GoString((*C.char)(unsafe.Pointer(dir)))
	if err := os.MkdirAll(goDir, 0o700); err != nil {
		return cErr(err)
	}
	constant.SetHomeDir(goDir)
	return nil
}

//export VoboSetSocketProtect
func VoboSetSocketProtect(fn C.vobo_protect_fn) {
	defer func() { _ = recover() }()
	cbMu.Lock()
	protectFn = fn
	cbMu.Unlock()

	if fn == nil {
		dialer.DefaultSocketHook = nil
		return
	}
	dialer.DefaultSocketHook = func(network, address string, conn syscall.RawConn) error {
		if isLoopbackAddr(address) {
			return nil
		}
		cbMu.RLock()
		cb := protectFn
		cbMu.RUnlock()
		if cb == nil {
			return nil
		}
		var hookErr error
		err := conn.Control(func(fd uintptr) {
			if C.vobo_call_protect(cb, C.int(fd)) == 0 {
				hookErr = errors.New("vpn protect socket failed")
			}
		})
		if err != nil {
			return err
		}
		return hookErr
	}
}

//export VoboSetPackageResolver
func VoboSetPackageResolver(fn C.vobo_pkg_fn) {
	defer func() { _ = recover() }()
	cbMu.Lock()
	pkgFn = fn
	cbMu.Unlock()

	if fn == nil {
		process.DefaultPackageNameResolver = nil
		return
	}
	process.DefaultPackageNameResolver = func(metadata *constant.Metadata) (string, error) {
		cbMu.RLock()
		cb := pkgFn
		cbMu.RUnlock()
		if cb == nil || metadata == nil {
			return "", process.ErrPlatformNotSupport
		}
		proto := 0
		switch metadata.NetWork {
		case constant.TCP:
			proto = syscall.IPPROTO_TCP
		case constant.UDP:
			proto = syscall.IPPROTO_UDP
		default:
			return "", process.ErrInvalidNetwork
		}
		srcIP := C.CString(metadata.SrcIP.Unmap().String())
		defer C.free(unsafe.Pointer(srcIP))
		dstIP := C.CString(metadata.DstIP.Unmap().String())
		defer C.free(unsafe.Pointer(dstIP))

		var outBuf [256]C.char
		var outUID C.uint32_t
		n := C.vobo_call_pkg(
			cb,
			C.int(proto),
			srcIP,
			C.int(metadata.SrcPort),
			dstIP,
			C.int(metadata.DstPort),
			&outBuf[0],
			C.int(len(outBuf)),
			&outUID,
		)
		if n < 0 || int(n) > len(outBuf) {
			return "", process.ErrNotFound
		}
		if outUID != 0 {
			metadata.Uid = uint32(outUID)
		}
		return C.GoStringN(&outBuf[0], n), nil
	}
}

//export VoboUpdateSystemDNS
func VoboUpdateSystemDNS(csvAddrs *C.vobo_char) {
	defer func() { _ = recover() }()
	if csvAddrs == nil {
		dns.UpdateSystemDNS(nil)
		return
	}
	raw := strings.TrimSpace(C.GoString((*C.char)(unsafe.Pointer(csvAddrs))))
	if raw == "" {
		dns.UpdateSystemDNS(nil)
		return
	}
	parts := strings.Split(raw, ",")
	addrs := make([]string, 0, len(parts))
	for _, p := range parts {
		if p = strings.TrimSpace(p); p != "" {
			addrs = append(addrs, p)
		}
	}
	dns.UpdateSystemDNS(addrs)
}

//export VoboValidate
func VoboValidate(yaml *C.vobo_char) (result *C.char) {
	defer recoverError(&result)
	if yaml == nil {
		return cErr(errors.New("yaml is null"))
	}
	cfg, err := executor.ParseWithBytes([]byte(C.GoString((*C.char)(unsafe.Pointer(yaml)))))
	if err != nil {
		return cErr(err)
	}
	if err := verifyAndBindDnsProxies(cfg); err != nil {
		return cErr(err)
	}
	return nil
}

func closeActiveConnections() {
	if statistic.DefaultManager == nil {
		return
	}
	statistic.DefaultManager.Range(func(c statistic.Tracker) bool {
		_ = c.Close()
		return true
	})
}

func applyWithFd(cfg *config.Config, tunFd int, reloadOnly bool) error {
	if err := validateTunState(activeDupedFd, tunFd, reloadOnly); err != nil {
		return err
	}
	if err := verifyAndBindDnsProxies(cfg); err != nil {
		return err
	}
	dupedThisCall := false
	if !reloadOnly {
		duped, err := syscall.Dup(tunFd)
		if err != nil {
			return fmt.Errorf("dup tun fd: %w", err)
		}
		syscall.CloseOnExec(duped)
		activeDupedFd = duped
		dupedThisCall = true
	}
	cfg.General.Tun.Enable = true
	cfg.General.Tun.FileDescriptor = activeDupedFd
	cfg.General.Tun.AutoRoute = false
	cfg.General.Tun.AutoDetectInterface = false
	cfg.General.Tun.DisableICMPForwarding = true
	// Upstream derives Inet4Address from the fake-IP range even in redir-host mode.
	cfg.General.Tun.Inet4Address = []netip.Prefix{netip.MustParsePrefix("172.19.0.1/30")}
	if reloadOnly {
		dns.FlushCacheWithDefaultResolver()
		closeActiveConnections()
		executor.ApplyConfig(cfg, true)
		dns.FlushCacheWithDefaultResolver()
		closeActiveConnections()
	} else {
		hub.ApplyConfig(cfg)
	}
	if !listener.GetTunConf().Enable {
		if dupedThisCall && activeDupedFd >= 0 {
			_ = syscall.Close(activeDupedFd)
			activeDupedFd = -1
		}
		return errors.New("tun unavailable")
	}
	return nil
}

//export VoboFlushNetwork
func VoboFlushNetwork() {
	defer func() { _ = recover() }()
	lifecycleMu.Lock()
	defer lifecycleMu.Unlock()
	if activeDupedFd < 0 {
		return
	}
	dns.FlushCacheWithDefaultResolver()
	closeActiveConnections()
}

//export VoboStart
func VoboStart(yaml *C.vobo_char, tunFd C.int) (result *C.char) {
	defer recoverError(&result)
	lifecycleMu.Lock()
	defer lifecycleMu.Unlock()
	if yaml == nil {
		return cErr(errors.New("yaml is null"))
	}
	cfg, err := executor.ParseWithBytes([]byte(C.GoString((*C.char)(unsafe.Pointer(yaml)))))
	if err != nil {
		return cErr(err)
	}
	if err := applyWithFd(cfg, int(tunFd), false); err != nil {
		return cErr(err)
	}
	return nil
}

//export VoboReload
func VoboReload(yaml *C.vobo_char) (result *C.char) {
	defer recoverError(&result)
	lifecycleMu.Lock()
	defer lifecycleMu.Unlock()
	if yaml == nil {
		return cErr(errors.New("yaml is null"))
	}
	cfg, err := executor.ParseWithBytes([]byte(C.GoString((*C.char)(unsafe.Pointer(yaml)))))
	if err != nil {
		return cErr(err)
	}
	if err := applyWithFd(cfg, -1, true); err != nil {
		return cErr(err)
	}
	return nil
}

//export VoboStop
func VoboStop() {
	defer func() { _ = recover() }()
	lifecycleMu.Lock()
	defer lifecycleMu.Unlock()
	tunnel.OnSuspend()
	route.ReCreateServer(&route.Config{})
	listener.PatchInboundListeners(nil, tunnel.Tunnel, true)
	listener.PatchTunnel(nil, tunnel.Tunnel)
	listener.ReCreateHTTP(0, tunnel.Tunnel)
	listener.ReCreateSocks(0, tunnel.Tunnel)
	listener.ReCreateRedir(0, tunnel.Tunnel)
	listener.ReCreateTProxy(0, tunnel.Tunnel)
	listener.ReCreateMixed(0, tunnel.Tunnel)
	listener.ReCreateShadowSocks("", tunnel.Tunnel)
	listener.ReCreateVmess("", tunnel.Tunnel)
	listener.ReCreateTuic(LC.TuicServer{Enable: false}, tunnel.Tunnel)
	dns.ReCreateServer("", nil, nil)
	ntp.ReCreateNTPService("", 0, "", nil, false)
	// Cleanup closes the listener but leaves LastTunConf intact. A new
	// establish/dup may reuse the same numbers and hit the Equal fast path.
	listener.ReCreateTun(LC.Tun{}, tunnel.Tunnel)
	executor.Shutdown()
	closeActiveConnections()
	activeDupedFd = -1
}

func main() {}
