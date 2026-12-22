DROP TABLE "server_experiment_results";
DROP TABLE "server_experiment_baselines";
ALTER TABLE "server_experiments"
	DROP CONSTRAINT "server_experiments_verdict_check",
	DROP COLUMN "changes",
	DROP COLUMN "conclusion",
	DROP COLUMN "verdict";
