package backend

import (
	"net/http"
	"net/http/httptest"
	"testing"
)

// fakeConfig 提供 Source/SodaBase 需要的只读配置视图。
type fakeConfig map[string]string

func (f fakeConfig) String(key, def string) string {
	if v, ok := f[key]; ok {
		return v
	}
	return def
}

func TestSourceDefaultsToQQ(t *testing.T) {
	for _, tc := range []struct {
		name string
		cfg  fakeConfig
		want string
	}{
		{"nil", nil, SourceQQ},
		{"empty", fakeConfig{}, SourceQQ},
		{"qq", fakeConfig{SourceConfigKey: SourceQQ}, SourceQQ},
		{"soda", fakeConfig{SourceConfigKey: SourceSoda}, SourceSoda},
		{"unknown falls back", fakeConfig{SourceConfigKey: "netease"}, SourceQQ},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := Source(tc.cfg); got != tc.want {
				t.Fatalf("Source = %q, want %q", got, tc.want)
			}
		})
	}
}

func TestSodaBaseDerivesFromQQPort(t *testing.T) {
	for _, tc := range []struct {
		name, qq, want string
	}{
		{"port+1", "http://127.0.0.1:18080", "http://127.0.0.1:18081"},
		{"host kept", "http://localhost:9080", "http://localhost:9081"},
		{"max port fallback", "http://127.0.0.1:65535", "http://127.0.0.1:18081"},
		{"malformed", "not a url", "http://127.0.0.1:18081"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := SodaBase(fakeConfig{}, tc.qq); got != tc.want {
				t.Fatalf("SodaBase(%q) = %q, want %q", tc.qq, got, tc.want)
			}
		})
	}
}

func TestSodaBaseExplicitOverride(t *testing.T) {
	cfg := fakeConfig{SodaBaseConfigKey: "  http://192.168.1.5:9000/  "}
	if got, want := SodaBase(cfg, "http://127.0.0.1:18080"), "http://192.168.1.5:9000"; got != want {
		t.Fatalf("SodaBase with override = %q, want %q", got, want)
	}
}

func TestProbeSodaHealthyAndUnreachable(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/health" {
			t.Errorf("path = %q, want /health", r.URL.Path)
		}
		w.WriteHeader(http.StatusOK)
	}))
	defer srv.Close()

	if st := ProbeSoda(srv.URL); !st.Bridge || st.Source != SourceSoda {
		t.Fatalf("healthy probe = %+v, want bridge ready", st)
	}

	bad := ProbeSoda("http://127.0.0.1:1")
	if bad.Bridge || bad.Message == "" {
		t.Fatalf("unreachable probe = %+v, want bridge=false with message", bad)
	}
}
