// Command deploy-step is one step a deployment runs as a CloudFormation custom resource: MILO_DEPLOY_STEP names it
// (see deploystep.Steps). It runs only in Lambda, on the Region of the function.
package main

import (
	"context"
	"os"

	"github.com/aws/aws-lambda-go/cfn"
	"github.com/aws/aws-lambda-go/lambda"
	"github.com/aws/aws-sdk-go-v2/config"

	"github.com/haandol/milo/server/internal/awssdk"
	"github.com/haandol/milo/server/internal/deploystep"
	"github.com/haandol/milo/server/internal/logging"
)

func main() {
	log := logging.New(os.Stderr, os.LookupEnv)
	cfg, err := config.LoadDefaultConfig(context.Background())
	if err != nil {
		log.Error("milo_deploy_step_configuration_failed")
		os.Exit(1)
	}
	name := os.Getenv("MILO_DEPLOY_STEP")
	step, ok := deploystep.Steps(awssdk.With(cfg))[name]
	if !ok {
		log.Error("milo_deploy_step_unknown", "step", name)
		os.Exit(1)
	}
	lambda.Start(cfn.LambdaWrap(step.Handler()))
}
