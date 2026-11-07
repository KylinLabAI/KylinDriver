// Windows x64 Go sample: the shared runner over the Go binding.
//
//	python test/e2e/sample_stub.py --json        (keep running; copy dav_url)
//	set KYLINDRIVER_E2E_STUB=<dav_url>
//	go run . --self-test --report build/reports/report-windows-x64-go.json
package main

import (
	"os"

	e2e "github.com/KylinLab/KylinDriver/samples/e2e/go"
)

func main() {
	os.Exit(e2e.Main(os.Args[1:]))
}
