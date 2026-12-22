import { faFlask } from '@fortawesome/free-solid-svg-icons';
import { Extension, type ExtensionContext } from 'shared';
import { SUPERUSER } from './api.ts';
import Experiments, { ServerExperiments } from './Experiments.tsx';
import ExperimentSettings from './ExperimentSettings.tsx';

class ServerExperimentsExtension extends Extension {
  constructor() {
    super();
    this.cardConfigurationPage = ExperimentSettings;
  }

  public initialize(context: ExtensionContext): void {
    context.extensionRegistry.enterRoutes((routes) =>
      routes.addAdminRoute({
        name: 'Experiments',
        icon: faFlask,
        path: '/experiments/*',
        element: Experiments,
        permission: SUPERUSER,
        category: 'infrastructure',
      }),
    );
    context.extensionRegistry.enterPages((pages) =>
      pages.enterAdmin((admin) =>
        admin.enterServers((servers) =>
          servers.enterView((view) =>
            view.enterSubNavigation((navigation) =>
              navigation.addItemInterceptor((items, { server }) => {
                items.push({
                  name: 'Experiments',
                  icon: faFlask,
                  path: '/experiments',
                  element: <ServerExperiments serverUuid={server.uuid} />,
                  permission: SUPERUSER,
                });
              }),
            ),
          ),
        ),
      ),
    );
  }
}

export default new ServerExperimentsExtension();
