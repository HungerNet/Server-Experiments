CREATE TABLE "server_experiment_runs" (
	"uuid" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"experiment_uuid" uuid NOT NULL,
	"name" text NOT NULL,
	"status" text NOT NULL,
	"stage" text,
	"error" text,
	"options" jsonb NOT NULL,
	"report" jsonb,
	"log" text,
	"cancel_requested" boolean DEFAULT false NOT NULL,
	"created_by_name" text NOT NULL,
	"heartbeat" timestamp NOT NULL,
	"created" timestamp NOT NULL,
	"finished" timestamp,
	CONSTRAINT "server_experiment_runs_status_check" CHECK ("status" IN ('running', 'passed', 'failed', 'cancelled')),
	CONSTRAINT "server_experiment_runs_experiment_uuid_fk" FOREIGN KEY ("experiment_uuid") REFERENCES "server_experiments"("uuid") ON DELETE CASCADE
);
CREATE INDEX "server_experiment_runs_experiment_uuid_idx" ON "server_experiment_runs" ("experiment_uuid");
CREATE UNIQUE INDEX "server_experiment_runs_running_idx" ON "server_experiment_runs" ("experiment_uuid") WHERE "status" = 'running';
