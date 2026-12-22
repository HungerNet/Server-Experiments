ALTER TABLE "server_experiments"
	ADD COLUMN "verdict" text,
	ADD COLUMN "conclusion" text DEFAULT '' NOT NULL,
	ADD COLUMN "changes" jsonb,
	ADD CONSTRAINT "server_experiments_verdict_check" CHECK ("verdict" IN ('success', 'failure', 'inconclusive'));
CREATE TABLE "server_experiment_baselines" (
	"experiment_uuid" uuid PRIMARY KEY NOT NULL,
	"files" jsonb NOT NULL,
	"contents" bytea NOT NULL,
	"is_complete" boolean NOT NULL,
	"created" timestamp NOT NULL,
	CONSTRAINT "server_experiment_baselines_experiment_uuid_fk" FOREIGN KEY ("experiment_uuid") REFERENCES "server_experiments"("uuid") ON DELETE CASCADE
);
CREATE TABLE "server_experiment_results" (
	"uuid" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"experiment_uuid" uuid NOT NULL,
	"title" text NOT NULL,
	"outcome" text NOT NULL,
	"details" text DEFAULT '' NOT NULL,
	"created_by_name" text NOT NULL,
	"created" timestamp NOT NULL,
	CONSTRAINT "server_experiment_results_outcome_check" CHECK ("outcome" IN ('pending', 'passed', 'failed')),
	CONSTRAINT "server_experiment_results_experiment_uuid_fk" FOREIGN KEY ("experiment_uuid") REFERENCES "server_experiments"("uuid") ON DELETE CASCADE
);
CREATE INDEX "server_experiment_results_experiment_uuid_idx" ON "server_experiment_results" ("experiment_uuid");
