//go:build windows

package backend

import "os/exec"

func setSysProcAttr(cmd *exec.Cmd) {}

func terminateProcess(cmd *exec.Cmd) {
	if cmd.Process == nil {
		return
	}
	_ = cmd.Process.Kill()
	_ = cmd.Process.Release()
}
