CREATE TABLE "server_experiment_applications" (
	"uuid" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"experiment_uuid" uuid NOT NULL,
	"server_uuid" uuid,
	"status" text NOT NULL,
	"error" text,
	"files" jsonb NOT NULL,
	"contents" bytea NOT NULL,
	"created_by_name" text NOT NULL,
	"undone_by_name" text,
	"heartbeat" timestamp NOT NULL,
	"created" timestamp NOT NULL,
	"undone" timestamp,
	CONSTRAINT "server_experiment_applications_status_check" CHECK ("status" IN ('applying', 'applied', 'failed', 'undoing', 'undone', 'interrupted')),
	CONSTRAINT "server_experiment_applications_experiment_uuid_fk" FOREIGN KEY ("experiment_uuid") REFERENCES "server_experiments"("uuid") ON DELETE CASCADE,
	CONSTRAINT "server_experiment_applications_server_uuid_fk" FOREIGN KEY ("server_uuid") REFERENCES "servers"("uuid") ON DELETE SET NULL
);
CREATE INDEX "server_experiment_applications_experiment_uuid_idx" ON "server_experiment_applications" ("experiment_uuid");
CREATE UNIQUE INDEX "server_experiment_applications_active_idx" ON "server_experiment_applications" ("server_uuid") WHERE "status" IN ('applying', 'undoing');
