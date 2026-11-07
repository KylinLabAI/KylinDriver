module github.com/KylinLab/KylinDriver/samples/sample-linux-go-test

go 1.22

require (
	github.com/KylinLab/KylinDriver/samples/e2e/go v0.0.0
	github.com/KylinLab/KylinDriver/wrappers/go v0.0.0
)

replace github.com/KylinLab/KylinDriver/samples/e2e/go => ../e2e/go

replace github.com/KylinLab/KylinDriver/wrappers/go => ../../wrappers/go
