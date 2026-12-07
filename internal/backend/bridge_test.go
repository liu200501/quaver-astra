package backend

import (
	"net/http"
	"net/http/httptest"
	"testing"
)

type bridgeTestConfig map[string]string

func (c bridgeTestConfig) String(key, def string) string {
	if v, ok := c[key]; ok {
		return v
	}
	return def
}

func TestStartSodaBridgeQQSourceDoesNotStart(t *testing.T) {
	b, err := StartSodaBridge(bridgeTestConfig{SourceConfigKey: SourceQQ}, "http://127.0.0.1:18080")
	if err != nil || b != nil {
		t.Fatalf("QQ 源不应启动 bridge: b=%v err=%v", b, err)
	}
}

func TestStartSodaBridgeReusesHealthyBridge(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/health" {
			w.WriteHeader(http.StatusOK)
		}
	}))
	defer srv.Close()
	cfg := bridgeTestConfig{
		SourceConfigKey:   SourceSoda,
		SodaBaseConfigKey: srv.URL,
	}
	b, err := StartSodaBridge(cfg, "http://127.0.0.1:18080")
	if err != nil {
		t.Fatalf("已有 bridge 应直接复用: %v", err)
	}
	if b == nil || b.cmd != nil {
		t.Fatalf("复用时不应启动子进程: %+v", b)
	}
	b.Close()
}
