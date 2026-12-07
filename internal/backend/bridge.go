package backend

import (
	"fmt"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"time"
)

// SodaBridge 管理按汽水源配置拉起的本地 bridge 子进程。QQ 源不启动它。
type SodaBridge struct {
	cmd *exec.Cmd
}

// SodaBridgeExecutable 返回同目录下随发布包分发的 bridge 名（含 .exe），
// 找不到时返回同名 PATH 查找用的字符串。
func SodaBridgeExecutable() string {
	name := "quaver-soda-bridge"
	if runtime.GOOS == "windows" {
		name += ".exe"
	}
	if exe, err := os.Executable(); err == nil {
		candidate := filepath.Join(filepath.Dir(exe), name)
		if info, err := os.Stat(candidate); err == nil && !info.IsDir() {
			return candidate
		}
	}
	return name
}

// StartSodaBridge 启动 bridge（若已就绪则直接返回nil）。
// 只有配置选择了汽水源、且能找到可执行文件时才会启动。
func StartSodaBridge(cfg interface {
	String(string, string) string
}, qqBase string) (*SodaBridge, error) {
	if Source(cfg) != SourceSoda {
		return nil, nil
	}
	base := SodaBase(cfg, qqBase)
	if ProbeSoda(base).Bridge {
		return &SodaBridge{}, nil
	}
	program := SodaBridgeExecutable()
	cmd := exec.Command(program)
	cmd.Env = os.Environ()
	if u, err := url.Parse(base); err == nil && u.Port() != "" {
		cmd.Env = append(cmd.Env, "SODA_BRIDGE_PORT="+u.Port())
	}
	if runtime.GOOS != "windows" {
		setSysProcAttr(cmd)
	}
	if err := cmd.Start(); err != nil {
		return nil, fmt.Errorf("启动汽水 bridge 失败（%s）: %w", program, err)
	}
	b := &SodaBridge{cmd: cmd}
	// 启动后短暂等待 /health，避免 UI 立刻发起必然失败的请求。
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		if ProbeSoda(base).Bridge {
			return b, nil
		}
		time.Sleep(150 * time.Millisecond)
	}
	b.Close()
	return nil, fmt.Errorf("汽水 bridge 已启动但 %s 未就绪", base)
}

// Close 终止本进程拉起的 bridge。幂等：外部已运行的 bridge 不会被终止。
func (b *SodaBridge) Close() {
	if b == nil || b.cmd == nil || b.cmd.Process == nil {
		return
	}
	terminateProcess(b.cmd)
	b.cmd = nil
}

// SodaBridgeHint 返回用户可读的 bridge 部署提示。
func SodaBridgeHint() string {
	return "请在发布包目录放置 " + filepath.Base(SodaBridgeExecutable()) +
		"，或在配置 " + SodaBaseConfigKey + " 指定已运行的 bridge 地址"
}
